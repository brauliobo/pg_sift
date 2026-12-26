//! Safe-Rust PG AST/Plan/Path host trait (`#![forbid(unsafe_code)]`) shared by
//! the `agg/plan` tail modules (`sift_pt_pg_cb` in `pg_hooks.c` / `path_build.c`).

/// Shared PG AST read/inspect opcodes (`pg_hooks.c:pt_read_dispatch`).
pub const PT_OP_TAG: u32 = 1;
pub const PT_OP_LIST: u32 = 2;
pub const PT_OP_QUERY: u32 = 3;
pub const PT_OP_RTE: u32 = 4;
pub const PT_OP_NODE_GET: u32 = 5;
pub const PT_OP_EXPR: u32 = 6;
pub const PT_OP_WALK_LIST: u32 = 7;

/// Shared PG AST build/mutate/plan/path opcodes (`path_build.c:sift_pt_build_dispatch`).
pub const PT_OP_BUILD: u32 = 100;
pub const PT_OP_SET: u32 = 101;
pub const PT_OP_MUTATE_CHILDREN: u32 = 102;

/// Node tag codes returned by `PT_OP_TAG` (`out[0]`).
pub const PT_TAG_NULL: u64 = 0;
pub const PT_TAG_QUERY: u64 = 1;
pub const PT_TAG_RTE: u64 = 2;
pub const PT_TAG_RTREF: u64 = 3;
pub const PT_TAG_FROM: u64 = 4;
pub const PT_TAG_JOIN: u64 = 5;
pub const PT_TAG_SETOP: u64 = 6;
pub const PT_TAG_TLE: u64 = 8;
pub const PT_TAG_SORT_GROUP: u64 = 9;
pub const PT_TAG_VAR: u64 = 10;
pub const PT_TAG_CONST: u64 = 11;
pub const PT_TAG_PARAM: u64 = 12;
pub const PT_TAG_RELABEL: u64 = 13;
pub const PT_TAG_OP: u64 = 14;
pub const PT_TAG_FUNC: u64 = 15;
pub const PT_TAG_BOOL: u64 = 16;
pub const PT_TAG_BOOLTEST: u64 = 17;
pub const PT_TAG_NULLTEST: u64 = 18;
pub const PT_TAG_CASE: u64 = 19;
pub const PT_TAG_CASEWHEN: u64 = 20;
pub const PT_TAG_COALESCE: u64 = 21;
pub const PT_TAG_NULLIF: u64 = 22;
pub const PT_TAG_DISTINCT: u64 = 23;
pub const PT_TAG_ROWCMP: u64 = 24;
pub const PT_TAG_SAOP: u64 = 25;
pub const PT_TAG_SUBLINK: u64 = 26;
pub const PT_TAG_SUBPLAN: u64 = 27;
pub const PT_TAG_AGGREF: u64 = 28;
pub const PT_TAG_WINFUNC: u64 = 29;
pub const PT_TAG_PHV: u64 = 31;
pub const PT_TAG_LIST: u64 = 32;
pub const PT_TAG_ARRAY: u64 = 33;
pub const PT_TAG_JSONEXPR: u64 = 36;
pub const PT_TAG_CUSTOM_SCAN: u64 = 37;
pub const PT_TAG_APPEND: u64 = 38;
pub const PT_TAG_MERGE_APPEND: u64 = 39;
pub const PT_TAG_SUBQUERY_SCAN: u64 = 40;
pub const PT_TAG_NESTLOOP: u64 = 41;
pub const PT_TAG_MATERIAL: u64 = 42;
pub const PT_TAG_MEMOIZE: u64 = 43;
pub const PT_TAG_RESULT: u64 = 44;
pub const PT_TAG_SORT: u64 = 45;
pub const PT_TAG_UNIQUE: u64 = 46;
pub const PT_TAG_AGG: u64 = 47;
pub const PT_TAG_HASH: u64 = 48;
pub const PT_TAG_LIMIT: u64 = 49;
pub const PT_TAG_CTESCAN: u64 = 50;
pub const PT_TAG_CUSTOM_PATH: u64 = 51;
pub const PT_TAG_PROJ_PATH: u64 = 52;
pub const PT_TAG_WINAGG_PATH: u64 = 53;
pub const PT_TAG_SUBQ_PATH: u64 = 54;
pub const PT_TAG_SORT_PATH: u64 = 55;
pub const PT_TAG_INCSORT_PATH: u64 = 56;
pub const PT_TAG_GATHER_PATH: u64 = 57;
pub const PT_TAG_GATHER_MERGE_PATH: u64 = 58;
pub const PT_TAG_AGG_PATH: u64 = 59;
pub const PT_TAG_GROUP_PATH: u64 = 60;
pub const PT_TAG_GSETS_PATH: u64 = 61;
pub const PT_TAG_NEST_PATH: u64 = 62;
pub const PT_TAG_MERGE_PATH: u64 = 63;
pub const PT_TAG_HASH_PATH: u64 = 64;
pub const PT_TAG_APPEND_PATH: u64 = 65;
pub const PT_TAG_MERGE_APPEND_PATH: u64 = 66;
pub const PT_TAG_MAT_PATH: u64 = 67;
pub const PT_TAG_MEMO_PATH: u64 = 68;
pub const PT_TAG_UNIQUE_PATH: u64 = 69;
pub const PT_TAG_LIMIT_PATH: u64 = 70;
pub const PT_TAG_LOCKROWS_PATH: u64 = 71;
pub const PT_TAG_OTHER: u64 = 99;

/// Query flag bits in `PT_OP_QUERY` subop 0 (`out[0]`).
pub const PT_QF_SELECT: u64 = 1 << 0;
pub const PT_QF_HAS_AGGS: u64 = 1 << 1;
pub const PT_QF_HAS_SUBLINKS: u64 = 1 << 2;
pub const PT_QF_HAS_WINFUNCS: u64 = 1 << 3;
pub const PT_QF_HAS_SRFS: u64 = 1 << 4;
pub const PT_QF_HAS_DISTINCT_ON: u64 = 1 << 5;
pub const PT_QF_HAS_MOD_CTE: u64 = 1 << 6;
pub const PT_QF_HAS_RLS: u64 = 1 << 7;
pub const PT_QF_HAS_SETOP: u64 = 1 << 8;
pub const PT_QF_HAS_GROUP: u64 = 1 << 9;
pub const PT_QF_HAS_GSETS: u64 = 1 << 10;
pub const PT_QF_HAS_HAVING: u64 = 1 << 11;
pub const PT_QF_HAS_DISTINCT: u64 = 1 << 12;
pub const PT_QF_HAS_SORT: u64 = 1 << 13;
pub const PT_QF_HAS_LIMIT: u64 = 1 << 14;
pub const PT_QF_HAS_OFFSET: u64 = 1 << 15;
pub const PT_QF_HAS_CTES: u64 = 1 << 16;
pub const PT_QF_HAS_ROWMARKS: u64 = 1 << 17;
pub const PT_QF_LIMIT_TIES: u64 = 1 << 19;
pub const PT_QF_HAS_PERMINFOS: u64 = 1 << 22;

pub const PT_RK_RELATION: u64 = 1;
pub const PT_RK_SUBQUERY: u64 = 2;
pub const PT_RK_JOIN: u64 = 3;
pub const PT_RK_FUNCTION: u64 = 4;
pub const PT_RK_VALUES: u64 = 5;
pub const PT_RK_CTE: u64 = 6;
pub const PT_RK_GROUP: u64 = 7;

/// RTE flag bits in `PT_OP_RTE` subop 0 (`out[0]`).
pub const PT_RF_INH: u64 = 1 << 16;
pub const PT_RF_LATERAL: u64 = 1 << 17;
pub const PT_RF_SEC_BARRIER: u64 = 1 << 18;
pub const PT_RF_SELF_REF: u64 = 1 << 19;
pub const PT_RF_TABLESAMPLE: u64 = 1 << 20;
pub const PT_RF_SEC_QUALS: u64 = 1 << 21;

/// Canonical relkind byte values (`out[0] >> 8 & 0xFF`).
pub const PT_RELKIND_RELATION: u64 = b'r' as u64;
pub const PT_RELKIND_PARTITIONED: u64 = b'p' as u64;
pub const PT_RELKIND_FOREIGN: u64 = b'f' as u64;

/// Canonical JoinType codes.
pub const PT_JOIN_INNER: u64 = 0;
pub const PT_JOIN_LEFT: u64 = 1;
pub const PT_JOIN_FULL: u64 = 2;
pub const PT_JOIN_RIGHT: u64 = 3;

/// Canonical SubLinkType codes.
pub const PT_SL_EXISTS: u64 = 0;
pub const PT_SL_ALL: u64 = 1;
pub const PT_SL_ANY: u64 = 2;
pub const PT_SL_EXPR: u64 = 3;

/// Canonical BoolExprType codes.
pub const PT_BOOL_AND: u64 = 0;
pub const PT_BOOL_OR: u64 = 1;
pub const PT_BOOL_NOT: u64 = 2;

/// Canonical BoolTestType codes.
pub const PT_BT_IS_TRUE: u64 = 0;
pub const PT_BT_IS_NOT_TRUE: u64 = 1;
pub const PT_BT_IS_FALSE: u64 = 2;
pub const PT_BT_IS_NOT_FALSE: u64 = 3;
pub const PT_BT_IS_UNKNOWN: u64 = 4;
pub const PT_BT_IS_NOT_UNKNOWN: u64 = 5;

/// Canonical NullTestType codes.
pub const PT_NT_IS_NULL: u64 = 0;
pub const PT_NT_IS_NOT_NULL: u64 = 1;

/// Canonical CTEMaterialize codes.
pub const PT_CTE_MAT_DEFAULT: u64 = 0;
pub const PT_CTE_MAT_ALWAYS: u64 = 1;
pub const PT_CTE_MAT_NEVER: u64 = 2;

/// Canonical ParamKind codes.
pub const PT_PARAM_EXTERN: u64 = 0;
pub const PT_PARAM_SUBLINK: u64 = 2;

/// Canonical catalog aggregate function name codes (`PT_EX_FUNC_NAME_KIND`).
pub const PT_FN_OTHER: u64 = 0;
pub const PT_FN_COUNT: u64 = 1;
pub const PT_FN_SUM: u64 = 2;
pub const PT_FN_AVG: u64 = 3;
pub const PT_FN_MIN: u64 = 4;
pub const PT_FN_MAX: u64 = 5;
pub const PT_FN_BOOL_AND: u64 = 6;
pub const PT_FN_BOOL_OR: u64 = 7;
pub const PT_FN_STRING_AGG: u64 = 8;
pub const PT_FN_ARRAY_AGG: u64 = 9;

/// Canonical date-shift function codes (`PT_EX_DATE_OP_KIND`).
pub const PT_DATE_OP_NONE: u64 = 0;
pub const PT_DATE_OP_PLI: u64 = 1;
pub const PT_DATE_OP_MII: u64 = 2;
pub const PT_DATE_OP_INT_PL_DATE: u64 = 3;
pub const PT_DATE_OP_PL_IV: u64 = 4;
pub const PT_DATE_OP_MI_IV: u64 = 5;
pub const PT_DATE_OP_IV_PL_DATE: u64 = 6;
pub const PT_DATE_OP_DATE_TS: u64 = 7;

/// Well-known PostgreSQL built-in OIDs.
pub const PT_OID_INVALID: u64 = 0;
pub const PT_OID_PG_CATALOG: u64 = 11;
pub const PT_OID_BOOL: u64 = 16;
pub const PT_OID_INT8: u64 = 20;
pub const PT_OID_INT2: u64 = 21;
pub const PT_OID_INT4: u64 = 23;
pub const PT_OID_FLOAT4: u64 = 700;
pub const PT_OID_FLOAT8: u64 = 701;
pub const PT_OID_DATE: u64 = 1082;
pub const PT_OID_INTERVAL: u64 = 1186;
pub const PT_OID_NUMERIC: u64 = 1700;
pub const PT_OID_FIRST_NORMAL: u64 = 16384;
pub const PT_OID_TEXT_LIKE_OP: u64 = 1209;
pub const PT_OID_BOOL_EQ_OP: u64 = 91;

/// Subops for `PT_OP_LIST`.
pub const PT_LS_LEN: i32 = 0;
pub const PT_LS_NTH: i32 = 1;
pub const PT_LS_NTH_INT: i32 = 2;
pub const PT_LS_NTH_OID: i32 = 3;
pub const PT_LS_MEMBER: i32 = 4;
pub const PT_LS_MEMBER_INT: i32 = 5;
pub const PT_LS_MEMBER_PTR: i32 = 6;
pub const PT_LS_APPEND: i32 = 7;
pub const PT_LS_CONCAT: i32 = 11;
pub const PT_LS_COPY: i32 = 12;
pub const PT_LS_COPY_TAIL: i32 = 14;
pub const PT_LS_FREE: i32 = 17;
pub const PT_LS_SET_NTH: i32 = 18;
pub const PT_LS_MAKE1: i32 = 20;
pub const PT_LS_MAKE2: i32 = 21;
pub const PT_LS_MAKE3: i32 = 22;

/// Subops for `PT_OP_NODE_GET`.
pub const PT_NG_VAR: i32 = 0;
pub const PT_NG_VAR2: i32 = 1;
pub const PT_NG_CONST: i32 = 2;
pub const PT_NG_OP: i32 = 3;
pub const PT_NG_FUNC: i32 = 4;
pub const PT_NG_BOOL: i32 = 5;
pub const PT_NG_BOOLTEST: i32 = 6;
pub const PT_NG_NULLTEST: i32 = 7;
pub const PT_NG_SUBLINK: i32 = 8;
pub const PT_NG_AGGREF: i32 = 9;
pub const PT_NG_AGGREF2: i32 = 10;
pub const PT_NG_JOIN: i32 = 11;
pub const PT_NG_FROM: i32 = 13;
pub const PT_NG_RTREF: i32 = 14;
pub const PT_NG_SETOP: i32 = 15;
pub const PT_NG_SETOP2: i32 = 16;
pub const PT_NG_TLE: i32 = 17;
pub const PT_NG_SGC: i32 = 18;
pub const PT_NG_CTE: i32 = 19;
pub const PT_NG_PARAM: i32 = 20;
pub const PT_NG_RELABEL: i32 = 21;
pub const PT_NG_CASE: i32 = 22;
pub const PT_NG_CASEWHEN: i32 = 23;
pub const PT_NG_ARGS: i32 = 24;
pub const PT_NG_DIST_SAOP: i32 = 25;
pub const PT_NG_ROWCMP: i32 = 26;
pub const PT_NG_ROWCMP_COLL: i32 = 27;
pub const PT_NG_PHV: i32 = 28;
pub const PT_NG_WINFUNC: i32 = 29;
pub const PT_NG_WINCLAUSE: i32 = 30;
pub const PT_NG_INTERVAL: i32 = 31;
pub const PT_NG_SUBPLAN: i32 = 34;
pub const PT_NG_SUBPLAN_TEST: i32 = 35;
pub const PT_NG_SJINFO: i32 = 37;
pub const PT_NG_RINFO: i32 = 38;
pub const PT_NG_OP_FLAGS: i32 = 39;

/// Subops for `PT_OP_EXPR`.
pub const PT_EX_EQUAL: i32 = 0;
pub const PT_EX_COPY: i32 = 1;
pub const PT_EX_TYPE_INFO: i32 = 2;
pub const PT_EX_ANDS_IMPLICIT: i32 = 3;
pub const PT_EX_ANDS_EXPLICIT: i32 = 4;
pub const PT_EX_AND_QUAL: i32 = 5;
pub const PT_EX_NOT_CLAUSE: i32 = 6;
pub const PT_EX_OR_CLAUSE: i32 = 7;
pub const PT_EX_IS_NOT: i32 = 8;
pub const PT_EX_VOLATILE: i32 = 9;
pub const PT_EX_VARS_LVL: i32 = 10;
pub const PT_EX_AGGS_LVL: i32 = 11;
pub const PT_EX_HAS_WINFUNC: i32 = 12;
pub const PT_EX_HAS_SUBLINK: i32 = 13;
pub const PT_EX_RET_SET: i32 = 14;
pub const PT_EX_MAY_RAISE: i32 = 15;
pub const PT_EX_NONSTRICT: i32 = 16;
pub const PT_EX_COLL_DET: i32 = 18;
pub const PT_EX_UNGROUP: i32 = 19;
pub const PT_EX_SGC_EXPR: i32 = 20;
pub const PT_EX_OP_META: i32 = 21;
pub const PT_EX_OP_PROPS: i32 = 22;
pub const PT_EX_FUNC_PROPS: i32 = 23;
pub const PT_EX_CONST_EQ: i32 = 24;
pub const PT_EX_BMS: i32 = 25;
pub const PT_EX_PULL_VARNOS: i32 = 26;
pub const PT_EX_NONNULLABLE: i32 = 27;
pub const PT_EX_INC_VARLEVELS: i32 = 28;
pub const PT_EX_TYPECACHE: i32 = 30;
pub const PT_EX_EQ_COMPAT: i32 = 31;
pub const PT_EX_STR_EQ: i32 = 32;
pub const PT_EX_FUNC_NAME_KIND: i32 = 33;
pub const PT_EX_MISC_CONTAINS: i32 = 34;
pub const PT_EX_TYPE_EQ_IMAGE: i32 = 35;
pub const PT_EX_RLS_PROPS: i32 = 36;
pub const PT_EX_QUERY_RAISES: i32 = 37;
pub const PT_EX_OPFAM_MEMBER: i32 = 38;
pub const PT_EX_FIX_OPFUNCIDS: i32 = 39;
pub const PT_EX_EVAL_CONST: i32 = 40;
pub const PT_EX_ONE_TABLE_TIES: i32 = 41;
pub const PT_EX_KEY_EQUALITY: i32 = 42;
pub const PT_EX_REL_PROPS: i32 = 43;
pub const PT_EX_TLE_BY_RESNO: i32 = 44;
pub const PT_EX_TLIST_MEMBER: i32 = 45;
pub const PT_EX_PULL_VAR_CLAUSE: i32 = 46;
pub const PT_EX_WIN_ISOLATES_KEY: i32 = 47;
pub const PT_EX_CONJUNCTS: i32 = 48;
pub const PT_EX_CHECK_INT: i32 = 49;
pub const PT_EX_DATE_OP_KIND: i32 = 50;
pub const PT_EX_IS_PG_COUNT: i32 = 51;
pub const PT_EX_AGGS_COUNT_ZERO: i32 = 52;
pub const PT_EX_CALL2_BOOL: i32 = 53;
pub const PT_EX_CALL1_DATUM: i32 = 54;
pub const PT_EX_HAS_OUTER_VARS: i32 = 55;
pub const PT_EX_IS_SIMPLE_ARM: i32 = 56;

/// Subops for `PT_OP_BUILD`.
pub const PT_BLD_VAR: i32 = 0;
pub const PT_BLD_CONST_INT4: i32 = 1;
pub const PT_BLD_CONST_BOOL: i32 = 3;
pub const PT_BLD_CONST_NULL: i32 = 4;
pub const PT_BLD_OPCLAUSE: i32 = 5;
pub const PT_BLD_BOOL: i32 = 6;
pub const PT_BLD_NULLTEST: i32 = 7;
pub const PT_BLD_BOOLTEST: i32 = 8;
pub const PT_BLD_COALESCE_ZERO: i32 = 10;
pub const PT_BLD_TLE: i32 = 11;
pub const PT_BLD_SUBLINK: i32 = 12;
pub const PT_BLD_CASE_WHEN: i32 = 17;
pub const PT_BLD_FUNC1: i32 = 21;
pub const PT_BLD_COERCE: i32 = 23;
pub const PT_BLD_SIMPLE_AGG: i32 = 31;
pub const PT_BLD_SUM_OF_EXPR: i32 = 33;

/// Subops for `PT_OP_SET`.
pub const PT_SET_Q_QUALS: i32 = 0;
pub const PT_SET_Q_HAVING: i32 = 1;
pub const PT_SET_Q_TLIST: i32 = 2;
pub const PT_SET_Q_SETOP: i32 = 3;
pub const PT_SET_Q_RTABLE: i32 = 5;
pub const PT_SET_Q_FLAGS: i32 = 6;
pub const PT_SET_Q_FROMLIST: i32 = 7;
pub const PT_SET_SL_FIELDS: i32 = 8;
pub const PT_SET_CTE_QUERY: i32 = 9;
pub const PT_SET_RTE_SUBQ: i32 = 11;
pub const PT_SET_RTE_GROUPEXPRS: i32 = 12;
pub const PT_SET_AGG_FILTER: i32 = 14;
pub const PT_SET_AGG_ARGS: i32 = 15;
pub const PT_SET_VAR_NULLING: i32 = 16;
pub const PT_SET_VAR_NO_ATT: i32 = 17;
pub const PT_SET_PHV_CLEAR_NULLING: i32 = 18;
pub const PT_SET_JOIN_QUALS: i32 = 19;
pub const PT_SET_JOIN_LARG: i32 = 20;
pub const PT_SET_TLE_EXPR: i32 = 21;
pub const PT_SET_OP_ARGS: i32 = 23;

/// Safe Rust host trait backed by `sift_pt_pg_cb` + optional module-local `ext_cb`.
pub trait PlanTailHost {
    type Error;

    /// Invokes the shared PG AST/Plan/Path callback (`sift_pt_pg_cb`).
    fn pg(&self, op: u32, a: u64, b: u64, c: u64, d: i32) -> Result<[u64; 4], Self::Error>;

    /// Invokes a module-local extension callback (`ext_cb`).
    #[allow(clippy::too_many_arguments)]
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        d: i32,
        in_u64: &[u64],
        in_i32: &[i32],
    ) -> Result<[u64; 4], Self::Error>;

    /// Mutates direct children of `node` via `expression_tree_mutator` using `new_children`.
    fn mutate_children(&self, node: u64, new_children: &[u64]) -> Result<u64, Self::Error>;
}

/// Decoded `Var` fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct VarInfo {
    pub varno: u32,
    pub varattno: i32,
    pub varlevelsup: u32,
    pub vartype: u64,
    pub varcollid: u64,
    pub has_nulling: bool,
}

/// Decoded `Const` fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ConstInfo {
    pub consttype: u64,
    pub consttypmod: i32,
    pub constcollid: u64,
    pub isnull: bool,
    pub byval: bool,
    pub len: i16,
    pub value: u64,
}

/// Decoded `OpExpr` fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct OpInfo {
    pub opno: u64,
    pub opfuncid: u64,
    pub resulttype: u64,
    pub inputcollid: u64,
    pub args: u64,
}

/// Decoded `TargetEntry` fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TleInfo {
    pub expr: u64,
    pub resno: i32,
    pub ressortgroupref: u32,
    pub resjunk: bool,
    pub resname: u64,
}

/// Decoded `Query` header fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryInfo {
    pub flags: u64,
    pub rtable: u64,
    pub jointree: u64,
    pub target_list: u64,
}

/// Decoded `RangeTblEntry` header fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RteInfo {
    pub raw: u64,
    pub relid: u64,
    pub ctelevelsup: u32,
    pub perminfoindex: u32,
}

impl RteInfo {
    #[inline]
    pub fn kind(&self) -> u64 {
        self.raw & 0xFF
    }

    #[inline]
    pub fn relkind(&self) -> u64 {
        (self.raw >> 8) & 0xFF
    }

    #[inline]
    pub fn flag(&self, bit: u64) -> bool {
        (self.raw & bit) != 0
    }
}

/// Convenience wrappers over [`PlanTailHost`].
pub trait PlanTailExt: PlanTailHost {
    #[inline]
    fn tag(&self, n: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_TAG, n, 0, 0, 0)?[0])
    }

    #[inline]
    fn strip_relabel(&self, n: u64, mode: u64) -> Result<(u64, u64), Self::Error> {
        let r = self.pg(PT_OP_TAG, n, mode, 0, 0)?;
        Ok((r[0], r[1]))
    }

    #[inline]
    fn list_len(&self, l: u64) -> Result<usize, Self::Error> {
        if l == 0 {
            return Ok(0);
        }
        Ok(self.pg(PT_OP_LIST, l, 0, 0, PT_LS_LEN)?[0] as usize)
    }

    #[inline]
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, i as u64, 0, PT_LS_NTH)?[0])
    }

    #[inline]
    fn list_nth_int(&self, l: u64, i: usize) -> Result<i32, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, i as u64, 0, PT_LS_NTH_INT)?[0] as i64 as i32)
    }

    #[inline]
    fn list_nth_oid(&self, l: u64, i: usize) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, i as u64, 0, PT_LS_NTH_OID)?[0])
    }

    #[inline]
    fn list_member(&self, l: u64, datum: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, datum, 0, PT_LS_MEMBER)?[0] != 0)
    }

    #[inline]
    fn list_member_int(&self, l: u64, v: i32) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, v as i64 as u64, 0, PT_LS_MEMBER_INT)?[0] != 0)
    }

    #[inline]
    fn list_member_ptr(&self, l: u64, ptr: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, ptr, 0, PT_LS_MEMBER_PTR)?[0] != 0)
    }

    #[inline]
    fn lappend(&self, l: u64, v: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, v, 0, PT_LS_APPEND)?[0])
    }

    #[inline]
    fn list_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, a, b, 0, PT_LS_CONCAT)?[0])
    }

    #[inline]
    fn list_copy(&self, l: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, 0, 0, PT_LS_COPY)?[0])
    }

    #[inline]
    fn list_copy_tail(&self, l: u64, nskip: usize) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, l, nskip as u64, 0, PT_LS_COPY_TAIL)?[0])
    }

    #[inline]
    fn list_free(&self, l: u64) -> Result<(), Self::Error> {
        if l != 0 {
            let _ = self.pg(PT_OP_LIST, l, 0, 0, PT_LS_FREE)?;
        }
        Ok(())
    }

    #[inline]
    fn list_make1(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, a, 0, 0, PT_LS_MAKE1)?[0])
    }

    #[inline]
    fn list_make2(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, a, b, 0, PT_LS_MAKE2)?[0])
    }

    #[inline]
    fn list_make3(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_LIST, a, b, c, PT_LS_MAKE3)?[0])
    }

    #[inline]
    fn list_collect(&self, l: u64) -> Result<Vec<u64>, Self::Error> {
        let n = self.list_len(l)?;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(self.list_nth(l, i)?);
        }
        Ok(out)
    }

    #[inline]
    fn query_info(&self, q: u64) -> Result<QueryInfo, Self::Error> {
        let r = self.pg(PT_OP_QUERY, q, 0, 0, 0)?;
        Ok(QueryInfo {
            flags: r[0],
            rtable: r[1],
            jointree: r[2],
            target_list: r[3],
        })
    }

    #[inline]
    fn query_part(&self, q: u64, sub: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(PT_OP_QUERY, q, 0, 0, sub)
    }

    #[inline]
    fn rte_info(&self, rte: u64) -> Result<RteInfo, Self::Error> {
        let r = self.pg(PT_OP_RTE, rte, 0, 0, 0)?;
        Ok(RteInfo {
            raw: r[0],
            relid: r[1],
            ctelevelsup: r[2] as u32,
            perminfoindex: r[3] as u32,
        })
    }

    #[inline]
    fn rte_part(&self, rte: u64, sub: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(PT_OP_RTE, rte, 0, 0, sub)
    }

    #[inline]
    fn rt_fetch(&self, rti: u32, rtable: u64) -> Result<u64, Self::Error> {
        self.list_nth(rtable, (rti - 1) as usize)
    }

    #[inline]
    fn var_info(&self, v: u64) -> Result<VarInfo, Self::Error> {
        let r = self.pg(PT_OP_NODE_GET, v, 0, 0, PT_NG_VAR)?;
        Ok(VarInfo {
            varno: r[0] as u32,
            varattno: r[1] as i64 as i32,
            varlevelsup: (r[2] & 0xFFFF_FFFF) as u32,
            vartype: r[2] >> 32,
            varcollid: r[3] & 0xFFFF_FFFF,
            has_nulling: (r[3] >> 32) != 0,
        })
    }

    #[inline]
    fn const_info(&self, c: u64) -> Result<ConstInfo, Self::Error> {
        let r = self.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_CONST)?;
        Ok(ConstInfo {
            consttype: r[0],
            consttypmod: r[1] as i64 as i32,
            constcollid: r[2] & 0xFFFF_FFFF,
            isnull: ((r[2] >> 32) & 1) != 0,
            byval: ((r[2] >> 33) & 1) != 0,
            len: ((r[2] >> 40) & 0xFFFF) as u16 as i16,
            value: r[3],
        })
    }

    #[inline]
    fn op_info(&self, op: u64) -> Result<OpInfo, Self::Error> {
        let r = self.pg(PT_OP_NODE_GET, op, 0, 0, PT_NG_OP)?;
        Ok(OpInfo {
            opno: r[0],
            opfuncid: r[1],
            resulttype: r[2] & 0xFFFF_FFFF,
            inputcollid: r[2] >> 32,
            args: r[3],
        })
    }

    #[inline]
    fn tle_info(&self, tle: u64) -> Result<TleInfo, Self::Error> {
        let r = self.pg(PT_OP_NODE_GET, tle, 0, 0, PT_NG_TLE)?;
        Ok(TleInfo {
            expr: r[0],
            resno: r[1] as i64 as i32,
            ressortgroupref: (r[2] & 0xFFFF_FFFF) as u32,
            resjunk: (r[2] >> 32) != 0,
            resname: r[3],
        })
    }

    #[inline]
    fn equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, b, 0, PT_EX_EQUAL)?[0] != 0)
    }

    #[inline]
    fn copy_obj(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, 0, 0, PT_EX_COPY)?[0])
    }

    #[inline]
    fn expr_type_info(&self, a: u64) -> Result<(u64, i32, u64), Self::Error> {
        let r = self.pg(PT_OP_EXPR, a, 0, 0, PT_EX_TYPE_INFO)?;
        Ok((r[0], r[1] as i64 as i32, r[2]))
    }

    #[inline]
    fn ands_implicit(&self, e: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, e, 0, 0, PT_EX_ANDS_IMPLICIT)?[0])
    }

    #[inline]
    fn ands_explicit(&self, l: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, l, 0, 0, PT_EX_ANDS_EXPLICIT)?[0])
    }

    #[inline]
    fn and_qual(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, b, 0, PT_EX_AND_QUAL)?[0])
    }

    #[inline]
    fn is_volatile(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, 0, 0, PT_EX_VOLATILE)?[0] != 0)
    }

    #[inline]
    fn vars_of_level(&self, a: u64, lvl: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, lvl, 0, PT_EX_VARS_LVL)?[0] != 0)
    }

    #[inline]
    fn aggs_of_level(&self, a: u64, lvl: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, lvl, 0, PT_EX_AGGS_LVL)?[0] != 0)
    }

    #[inline]
    fn has_sublink(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, 0, 0, PT_EX_HAS_SUBLINK)?[0] != 0)
    }

    #[inline]
    fn may_raise(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PT_OP_EXPR, a, 0, 0, PT_EX_MAY_RAISE)?[0] != 0)
    }

    #[inline]
    fn check_interrupts(&self) -> Result<(), Self::Error> {
        let _ = self.pg(PT_OP_EXPR, 0, 0, 0, PT_EX_CHECK_INT)?;
        Ok(())
    }

    /// Collects direct children of `node` via `expression_tree_walker` (`mode=0`),
    /// `expression_tree_mutator` (`mode=1`), or `query_tree_walker` (`mode=2`, `flags` in `b`).
    #[inline]
    fn walk_children(&self, node: u64, mode: i32, flags: u64) -> Result<Vec<u64>, Self::Error> {
        let list = self.pg(PT_OP_WALK_LIST, node, flags, 0, mode)?[0];
        let v = self.list_collect(list)?;
        self.list_free(list)?;
        Ok(v)
    }

    #[inline]
    fn make_var(
        &self,
        varno: u32,
        attno: i32,
        typ: u64,
        typmod: i32,
        coll: u64,
    ) -> Result<u64, Self::Error> {
        Ok(self.pg(
            PT_OP_BUILD,
            (varno as u64) | ((attno as u64) << 32),
            typ | (u64::from(typmod as u32) << 32),
            coll,
            PT_BLD_VAR,
        )?[0])
    }

    #[inline]
    fn make_null_like(&self, expr: u64) -> Result<u64, Self::Error> {
        let (t, m, c) = self.expr_type_info(expr)?;
        Ok(self.pg(
            PT_OP_BUILD,
            t | (u64::from(m as u32) << 32),
            c,
            0,
            PT_BLD_CONST_NULL,
        )?[0])
    }
}

impl<H: PlanTailHost + ?Sized> PlanTailExt for H {}

/// Mutates direct children of `node` via `expression_tree_mutator`, passing each child through `f`.
pub fn mutate_kids<H: PlanTailHost>(
    h: &H,
    node: u64,
    skip_const: u64,
    mut f: impl FnMut(u64) -> Result<u64, H::Error>,
) -> Result<u64, H::Error> {
    let kids = h.walk_children(node, 1, skip_const)?;
    let mut out = Vec::with_capacity(kids.len());
    for k in kids {
        out.push(f(k)?);
    }
    h.mutate_children(node, &out)
}

/// Walks a `UNION ALL` `SetOperationStmt` tree and collects `(rti, subquery)` pairs for each arm.
pub fn collect_union_all_arms<H: PlanTailHost>(
    h: &H,
    rtable: u64,
    node: u64,
    max_arms: usize,
    rej_sb: bool,
    out: &mut Vec<(u32, u64)>,
    arm_ok: &mut impl FnMut(u64) -> Result<bool, H::Error>,
) -> Result<bool, H::Error> {
    h.check_interrupts()?;
    match h.tag(node)? {
        PT_TAG_RTREF => {
            if max_arms > 0 && out.len() >= max_arms {
                return Ok(false);
            }
            let rti = h.pg(PT_OP_NODE_GET, node, 0, 0, PT_NG_RTREF)?[0] as u32;
            let rte = h.rt_fetch(rti, rtable)?;
            let ri = h.rte_info(rte)?;
            if ri.kind() != PT_RK_SUBQUERY || (rej_sb && ri.flag(PT_RF_SEC_BARRIER)) {
                return Ok(false);
            }
            let sub = h.rte_part(rte, 1)?[0];
            if !arm_ok(sub)? {
                return Ok(false);
            }
            out.push((rti, sub));
            Ok(true)
        }
        PT_TAG_SETOP => {
            let so = h.pg(PT_OP_NODE_GET, node, 0, 0, PT_NG_SETOP)?;
            Ok((so[0] & 0xFF) == 1
                && (so[0] >> 8) != 0
                && collect_union_all_arms(h, rtable, so[1], max_arms, rej_sb, out, arm_ok)?
                && collect_union_all_arms(h, rtable, so[2], max_arms, rej_sb, out, arm_ok)?)
        }
        _ => Ok(false),
    }
}
