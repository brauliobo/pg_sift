//! PostgreSQL planner host operations and node kinds.
pub(crate) const PT_TAG_QUERY: u64 = 1;
pub(crate) const PT_TAG_RTE: u64 = 2;
pub(crate) const PT_TAG_RTREF: u64 = 3;
pub(crate) const PT_TAG_FROM: u64 = 4;
pub(crate) const PT_TAG_JOIN: u64 = 5;
pub(crate) const PT_TAG_SETOP: u64 = 6;
pub(crate) const PT_TAG_TLE: u64 = 8;
pub(crate) const PT_TAG_SORT_GROUP: u64 = 9;
pub(crate) const PT_TAG_VAR: u64 = 10;
pub(crate) const PT_TAG_CONST: u64 = 11;
pub(crate) const PT_TAG_PARAM: u64 = 12;
pub(crate) const PT_TAG_RELABEL: u64 = 13;
pub(crate) const PT_TAG_OP: u64 = 14;
pub(crate) const PT_TAG_FUNC: u64 = 15;
pub(crate) const PT_TAG_BOOL: u64 = 16;
pub(crate) const PT_TAG_BOOLTEST: u64 = 17;
pub(crate) const PT_TAG_NULLTEST: u64 = 18;
pub(crate) const PT_TAG_CASE: u64 = 19;
pub(crate) const PT_TAG_CASEWHEN: u64 = 20;
pub(crate) const PT_TAG_COALESCE: u64 = 21;
pub(crate) const PT_TAG_NULLIF: u64 = 22;
pub(crate) const PT_TAG_DISTINCT: u64 = 23;
pub(crate) const PT_TAG_ROWCMP: u64 = 24;
pub(crate) const PT_TAG_SAOP: u64 = 25;
pub(crate) const PT_TAG_SUBLINK: u64 = 26;
pub(crate) const PT_TAG_SUBPLAN: u64 = 27;
pub(crate) const PT_TAG_AGGREF: u64 = 28;
pub(crate) const PT_TAG_WINFUNC: u64 = 29;
pub(crate) const PT_TAG_PHV: u64 = 31;
pub(crate) const PT_TAG_LIST: u64 = 32;
pub(crate) const PT_TAG_ARRAY: u64 = 33;
pub(crate) const PT_TAG_JSONEXPR: u64 = 36;
pub(crate) const PT_TAG_CUSTOM_SCAN: u64 = 37;
pub(crate) const PT_TAG_APPEND: u64 = 38;
pub(crate) const PT_TAG_MERGE_APPEND: u64 = 39;
pub(crate) const PT_TAG_SUBQUERY_SCAN: u64 = 40;
pub(crate) const PT_TAG_NESTLOOP: u64 = 41;
pub(crate) const PT_TAG_MATERIAL: u64 = 42;
pub(crate) const PT_TAG_MEMOIZE: u64 = 43;
pub(crate) const PT_TAG_RESULT: u64 = 44;
pub(crate) const PT_TAG_SORT: u64 = 45;
pub(crate) const PT_TAG_UNIQUE: u64 = 46;
pub(crate) const PT_TAG_AGG: u64 = 47;
pub(crate) const PT_TAG_HASH: u64 = 48;
pub(crate) const PT_TAG_LIMIT: u64 = 49;
pub(crate) const PT_TAG_CTESCAN: u64 = 50;
pub(crate) const PT_TAG_CUSTOM_PATH: u64 = 51;
pub(crate) const PT_TAG_PROJ_PATH: u64 = 52;
pub(crate) const PT_TAG_WINAGG_PATH: u64 = 53;
pub(crate) const PT_TAG_SUBQ_PATH: u64 = 54;
pub(crate) const PT_TAG_SORT_PATH: u64 = 55;
pub(crate) const PT_TAG_INCSORT_PATH: u64 = 56;
pub(crate) const PT_TAG_GATHER_PATH: u64 = 57;
pub(crate) const PT_TAG_GATHER_MERGE_PATH: u64 = 58;
pub(crate) const PT_TAG_AGG_PATH: u64 = 59;
pub(crate) const PT_TAG_GROUP_PATH: u64 = 60;
pub(crate) const PT_TAG_GSETS_PATH: u64 = 61;
pub(crate) const PT_TAG_NEST_PATH: u64 = 62;
pub(crate) const PT_TAG_MERGE_PATH: u64 = 63;
pub(crate) const PT_TAG_HASH_PATH: u64 = 64;
pub(crate) const PT_TAG_APPEND_PATH: u64 = 65;
pub(crate) const PT_TAG_MERGE_APPEND_PATH: u64 = 66;
pub(crate) const PT_TAG_MAT_PATH: u64 = 67;
pub(crate) const PT_TAG_MEMO_PATH: u64 = 68;
pub(crate) const PT_TAG_UNIQUE_PATH: u64 = 69;
pub(crate) const PT_TAG_LIMIT_PATH: u64 = 70;
pub(crate) const PT_TAG_LOCKROWS_PATH: u64 = 71;

pub(crate) const PT_QF_SELECT: u64 = 1 << 0;
pub(crate) const PT_QF_HAS_AGGS: u64 = 1 << 1;
pub(crate) const PT_QF_HAS_SUBLINKS: u64 = 1 << 2;
pub(crate) const PT_QF_HAS_WINFUNCS: u64 = 1 << 3;
pub(crate) const PT_QF_HAS_SRFS: u64 = 1 << 4;
pub(crate) const PT_QF_HAS_DISTINCT_ON: u64 = 1 << 5;
pub(crate) const PT_QF_HAS_MOD_CTE: u64 = 1 << 6;
pub(crate) const PT_QF_HAS_RLS: u64 = 1 << 7;
pub(crate) const PT_QF_HAS_SETOP: u64 = 1 << 8;
pub(crate) const PT_QF_HAS_GROUP: u64 = 1 << 9;
pub(crate) const PT_QF_HAS_GSETS: u64 = 1 << 10;
pub(crate) const PT_QF_HAS_HAVING: u64 = 1 << 11;
pub(crate) const PT_QF_HAS_DISTINCT: u64 = 1 << 12;
pub(crate) const PT_QF_HAS_SORT: u64 = 1 << 13;
pub(crate) const PT_QF_HAS_LIMIT: u64 = 1 << 14;
pub(crate) const PT_QF_HAS_OFFSET: u64 = 1 << 15;
pub(crate) const PT_QF_HAS_CTES: u64 = 1 << 16;
pub(crate) const PT_QF_HAS_ROWMARKS: u64 = 1 << 17;
pub(crate) const PT_QF_LIMIT_TIES: u64 = 1 << 19;
pub(crate) const PT_QF_HAS_PERMINFOS: u64 = 1 << 22;

pub(crate) const PT_RK_RELATION: u64 = 1;
pub(crate) const PT_RK_SUBQUERY: u64 = 2;
pub(crate) const PT_RK_JOIN: u64 = 3;
pub(crate) const PT_RK_FUNCTION: u64 = 4;
pub(crate) const PT_RK_VALUES: u64 = 5;
pub(crate) const PT_RK_CTE: u64 = 6;
pub(crate) const PT_RK_GROUP: u64 = 7;

pub(crate) const PT_RF_INH: u64 = 1 << 16;
pub(crate) const PT_RF_LATERAL: u64 = 1 << 17;
pub(crate) const PT_RF_SEC_BARRIER: u64 = 1 << 18;
pub(crate) const PT_RF_SELF_REF: u64 = 1 << 19;
pub(crate) const PT_RF_TABLESAMPLE: u64 = 1 << 20;
pub(crate) const PT_RF_SEC_QUALS: u64 = 1 << 21;

/// Canonical relkind byte values (`out[0] >> 8 & 0xFF`).
pub(crate) const PT_RELKIND_RELATION: u64 = b'r' as u64;
pub(crate) const PT_RELKIND_PARTITIONED: u64 = b'p' as u64;
pub(crate) const PT_RELKIND_FOREIGN: u64 = b'f' as u64;

/// Canonical JoinType codes.
pub(crate) const PT_JOIN_INNER: u64 = 0;
pub(crate) const PT_JOIN_LEFT: u64 = 1;
pub(crate) const PT_JOIN_FULL: u64 = 2;
pub(crate) const PT_JOIN_RIGHT: u64 = 3;

/// Canonical SubLinkType codes.
pub(crate) const PT_SL_EXISTS: u64 = 0;
pub(crate) const PT_SL_ALL: u64 = 1;
pub(crate) const PT_SL_ANY: u64 = 2;
pub(crate) const PT_SL_EXPR: u64 = 3;

/// Canonical BoolExprType codes.
pub(crate) const PT_BOOL_AND: u64 = 0;
pub(crate) const PT_BOOL_OR: u64 = 1;
pub(crate) const PT_BOOL_NOT: u64 = 2;

/// Canonical BoolTestType codes.
pub(crate) const PT_BT_IS_TRUE: u64 = 0;
pub(crate) const PT_BT_IS_NOT_TRUE: u64 = 1;
pub(crate) const PT_BT_IS_FALSE: u64 = 2;
pub(crate) const PT_BT_IS_NOT_FALSE: u64 = 3;
pub(crate) const PT_BT_IS_UNKNOWN: u64 = 4;
pub(crate) const PT_BT_IS_NOT_UNKNOWN: u64 = 5;

/// Canonical NullTestType codes.
pub(crate) const PT_NT_IS_NULL: u64 = 0;
pub(crate) const PT_NT_IS_NOT_NULL: u64 = 1;

/// Canonical CTEMaterialize codes.
pub(crate) const PT_CTE_MAT_DEFAULT: u64 = 0;
pub(crate) const PT_CTE_MAT_ALWAYS: u64 = 1;
pub(crate) const PT_CTE_MAT_NEVER: u64 = 2;

/// Canonical ParamKind codes.
pub(crate) const PT_PARAM_EXTERN: u64 = 0;
pub(crate) const PT_PARAM_SUBLINK: u64 = 2;

/// Canonical catalog aggregate function name codes (`PT_EX_FUNC_NAME_KIND`).
pub(crate) const PT_FN_OTHER: u64 = 0;
pub(crate) const PT_FN_COUNT: u64 = 1;
pub(crate) const PT_FN_SUM: u64 = 2;
pub(crate) const PT_FN_AVG: u64 = 3;
pub(crate) const PT_FN_MIN: u64 = 4;
pub(crate) const PT_FN_MAX: u64 = 5;
pub(crate) const PT_FN_BOOL_AND: u64 = 6;
pub(crate) const PT_FN_BOOL_OR: u64 = 7;
pub(crate) const PT_FN_STRING_AGG: u64 = 8;
pub(crate) const PT_FN_ARRAY_AGG: u64 = 9;

pub(crate) const PT_DATE_KIND_PLI: u64 = 1;
pub(crate) const PT_DATE_KIND_MII: u64 = 2;
pub(crate) const PT_DATE_KIND_INT_PL_DATE: u64 = 3;
pub(crate) const PT_DATE_KIND_PL_IV: u64 = 4;
pub(crate) const PT_DATE_KIND_MI_IV: u64 = 5;
pub(crate) const PT_DATE_KIND_IV_PL_DATE: u64 = 6;
pub(crate) const PT_DATE_KIND_DATE_TS: u64 = 7;

/// Well-known PostgreSQL built-in OIDs.
pub(crate) const PT_OID_INVALID: u64 = 0;
pub(crate) const PT_OID_PG_CATALOG: u64 = 11;
pub(crate) const PT_OID_BOOL: u64 = 16;
pub(crate) const PT_OID_INT8: u64 = 20;
pub(crate) const PT_OID_INT2: u64 = 21;
pub(crate) const PT_OID_INT4: u64 = 23;
pub(crate) const PT_OID_FLOAT4: u64 = 700;
pub(crate) const PT_OID_FLOAT8: u64 = 701;
pub(crate) const PT_OID_DATE: u64 = 1082;
pub(crate) const PT_OID_INTERVAL: u64 = 1186;
pub(crate) const PT_OID_NUMERIC: u64 = 1700;
pub(crate) const PT_OID_FIRST_NORMAL: u64 = 16384;
pub(crate) const PT_OID_TEXT_LIKE_OP: u64 = 1209;
pub(crate) const PT_OID_BOOL_EQ_OP: u64 = 91;

pub trait PlanTailHost {
    type Error;

    fn inspect_tag(&self, node: u64, mode: u64) -> Result<(u64, u64), Self::Error>;
    fn read_query(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_grouping(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_ordering(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_dependencies(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_rte(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_rte_source(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_rte_join(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn mutate_expr(
        &self,
        node: u64,
        f: &mut dyn FnMut(u64) -> Result<Option<u64>, Self::Error>,
    ) -> Result<u64, Self::Error> {
        if node == 0 {
            return Ok(0);
        }
        if let Some(repl) = f(node)? {
            return Ok(repl);
        }
        let kids: Vec<u64> = self.walk_children(node, 1, 0)?.collect();
        let out: Vec<_> = (kids)
            .into_iter()
            .map(|k| self.mutate_expr(k, f))
            .collect::<Result<_, _>>()?;
        self.mutate_children(node, &out)
    }
    fn visit_children(
        &self,
        a: u64,
        d: i32,
        b: u64,
        f: &mut dyn FnMut(u64) -> Result<bool, Self::Error>,
    ) -> Result<bool, Self::Error> {
        for k in self.walk_children(a, d, b)? {
            if f(k)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn walk_children(
        &self,
        node: u64,
        mode: i32,
        flags: u64,
    ) -> Result<impl ExactSizeIterator<Item = u64>, Self::Error>;
    fn build_bool(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn build_booltest(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn build_case_when(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn build_coalesce_zero(&self, a: u64) -> Result<u64, Self::Error>;
    fn build_coerce(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn build_const_bool(&self, a: u64) -> Result<u64, Self::Error>;
    fn build_const_int4(&self, a: u64) -> Result<u64, Self::Error>;
    fn build_const_null(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn build_func1(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn build_nulltest(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn build_opclause(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn build_simple_agg(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn build_sublink(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn build_sum_of_expr(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn build_tle(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn build_var(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn expr_aggs_count_zero(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_aggs_lvl(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_ands_explicit(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_ands_implicit(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_and_qual(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn bitmap_empty(&self, a: u64) -> Result<bool, Self::Error>;
    fn bitmap_membership(&self, a: u64) -> Result<u64, Self::Error>;
    fn bitmap_first(&self, a: u64) -> Result<i32, Self::Error>;
    fn bitmap_contains(&self, a: u64, b: i32) -> Result<bool, Self::Error>;
    fn bitmap_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn bitmap_subset(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn bitmap_next(&self, a: u64, b: i32) -> Result<i32, Self::Error>;
    fn bitmap_singleton(&self, a: u64) -> Result<u64, Self::Error>;
    fn bitmap_copy(&self, a: u64) -> Result<u64, Self::Error>;
    fn bitmap_union(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_call1_datum(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_call2_bool(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn expr_check_int(&self) -> Result<(), Self::Error>;
    fn expr_coll_det(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_conjuncts(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_const_eq(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_copy(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_date_op_kind(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_equal(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_eq_compat(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_eval_const(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_fix_opfuncids(&self, a: u64) -> Result<(), Self::Error>;
    fn expr_func_name_kind(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_func_props(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_has_outer_vars(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_has_sublink(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_has_winfunc(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_inc_varlevels(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn expr_is_not(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_is_pg_count(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_is_simple_arm(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn expr_key_equality(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_may_raise(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_misc_contains(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_nonnullable(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_nonstrict(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_not_clause(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_one_table_ties(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_opfam_member(&self, a: u64, b: u64, c: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_op_meta(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_op_props(&self, a: u64, b: u64, c: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_or_clause(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_pull_varnos(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn expr_pull_var_clause(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_query_raises(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_rel_props(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_ret_set(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_rpg_list_props(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_sgc_expr(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_str_eq(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_tle_by_resno(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_tlist_member(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_typecache(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_type_eq_image(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn expr_type_info(&self, a: u64) -> Result<(u64, i32, u64), Self::Error>;
    fn expr_ungroup(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_vars_lvl(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn expr_volatile(&self, a: u64) -> Result<u64, Self::Error>;
    fn expr_win_isolates_key(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn pg_list_append(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_copy(&self, a: u64) -> Result<u64, Self::Error>;
    fn pg_list_copy_tail(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    #[inline]
    fn list_collect(&self, l: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        let n = self.pg_list_len(l)? as usize;
        let mut out = sift_host::StackVec::with_capacity(n);
        for i in 0..n {
            out.push(self.pg_list_nth(l, i as u64)?);
        }
        Ok(out)
    }

    fn pg_list_len(&self, a: u64) -> Result<u64, Self::Error>;
    fn pg_list_make1(&self, a: u64) -> Result<u64, Self::Error>;
    fn pg_list_make2(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_make3(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error>;
    fn pg_list_member(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_member_int(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_member_ptr(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_nth(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_nth_int(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_nth_oid(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn pg_list_set_nth(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn read_aggref(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_aggref2(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_args(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_bool(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_booltest(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_case(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_casewhen(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_const(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_cte(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_dist_saop(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_from(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_func(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_interval(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_join(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_nulltest(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_op(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_op_flags(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_param(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_phv(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_relabel(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_rinfo(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_rowcmp(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_rowcmp_coll(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_rtref(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_setop(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_setop2(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_sgc(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_sjinfo(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_sublink(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_subplan(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_subplan_test(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_tle(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_var(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_var2(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_window_clause(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_window_offsets(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn read_winfunc(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn set_agg_args(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_agg_filter(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_cte_query(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_join_larg(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_join_quals(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_op_args(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_phv_clear_nulling(&self, a: u64) -> Result<(), Self::Error>;
    fn set_q_flags(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_q_fromlist(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_q_having(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_q_quals(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_q_rtable(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_q_setop(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_q_tlist(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_rte_groupexprs(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_rte_subq(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    fn set_sl_fields(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_tle_expr(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_var_no_att(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error>;
    fn set_var_nulling(&self, a: u64, b: u64) -> Result<(), Self::Error>;
    /// Invokes a module-local extension callback (`ext_cb`).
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
pub(crate) struct VarInfo {
    pub varno: u32,
    pub varattno: i32,
    pub varlevelsup: u32,
    pub vartype: u64,
    pub varcollid: u64,
    pub has_nulling: bool,
}

/// Decoded `Const` fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConstInfo {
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
pub(crate) struct OpInfo {
    pub opno: u64,
    pub opfuncid: u64,
    pub resulttype: u64,
    pub inputcollid: u64,
    pub args: u64,
}

/// Decoded `TargetEntry` fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TleInfo {
    pub expr: u64,
    pub resno: i32,
    pub ressortgroupref: u32,
    pub resjunk: bool,
    pub resname: u64,
}

/// Decoded `Query` header fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct QueryInfo {
    pub flags: u64,
    pub rtable: u64,
    pub jointree: u64,
    pub target_list: u64,
}

/// Decoded `RangeTblEntry` header fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RteInfo {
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
pub(crate) trait PlanTailExt: PlanTailHost {
    #[inline]
    fn tag(&self, n: u64) -> Result<u64, Self::Error> {
        Ok(self.inspect_tag(n, 0)?.0)
    }

    #[inline]
    fn strip_relabel(&self, n: u64, mode: u64) -> Result<(u64, u64), Self::Error> {
        self.inspect_tag(n, mode)
    }

    #[inline]
    fn list_len(&self, l: u64) -> Result<usize, Self::Error> {
        if l == 0 {
            return Ok(0);
        }
        Ok(self.pg_list_len(l)? as usize)
    }

    #[inline]
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, Self::Error> {
        Ok(self.pg_list_nth(l, i as u64)?)
    }

    #[inline]
    fn list_nth_int(&self, l: u64, i: usize) -> Result<i32, Self::Error> {
        Ok(self.pg_list_nth_int(l, i as u64)? as i64 as i32)
    }

    #[inline]
    fn list_nth_oid(&self, l: u64, i: usize) -> Result<u64, Self::Error> {
        Ok(self.pg_list_nth_oid(l, i as u64)?)
    }

    #[inline]
    fn list_ints(&self, l: u64) -> Result<sift_host::StackVec<i32, 16>, Self::Error> {
        let n = self.list_len(l)?;
        let mut out = sift_host::StackVec::with_capacity(n);
        for i in 0..n {
            out.push(self.list_nth_int(l, i)?);
        }
        Ok(out)
    }

    #[inline]
    fn list_oids(&self, l: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        let n = self.list_len(l)?;
        let mut out = sift_host::StackVec::with_capacity(n);
        for i in 0..n {
            out.push(self.list_nth_oid(l, i)?);
        }
        Ok(out)
    }

    #[inline]
    fn list_single(&self, l: u64) -> Result<Option<u64>, Self::Error> {
        if self.list_len(l)? != 1 {
            return Ok(None);
        }
        Ok(Some(self.list_nth(l, 0)?))
    }

    #[inline]
    fn list_pair(&self, l: u64) -> Result<Option<(u64, u64)>, Self::Error> {
        if self.list_len(l)? != 2 {
            return Ok(None);
        }
        Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
    }

    #[inline]
    fn list_member(&self, l: u64, datum: u64) -> Result<bool, Self::Error> {
        Ok(self.pg_list_member(l, datum)? != 0)
    }

    #[inline]
    fn list_member_int(&self, l: u64, v: i32) -> Result<bool, Self::Error> {
        Ok(self.pg_list_member_int(l, v as i64 as u64)? != 0)
    }

    #[inline]
    fn list_member_ptr(&self, l: u64, ptr: u64) -> Result<bool, Self::Error> {
        Ok(self.pg_list_member_ptr(l, ptr)? != 0)
    }

    #[inline]
    fn lappend(&self, l: u64, v: u64) -> Result<u64, Self::Error> {
        Ok(self.pg_list_append(l, v)?)
    }

    #[inline]
    fn list_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg_list_concat(a, b)?)
    }

    #[inline]
    fn list_copy_tail(&self, l: u64, nskip: usize) -> Result<u64, Self::Error> {
        Ok(self.pg_list_copy_tail(l, nskip as u64)?)
    }

    #[inline]
    fn list_make1(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(self.pg_list_make1(a)?)
    }

    #[inline]
    fn list_make2(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg_list_make2(a, b)?)
    }

    #[inline]
    fn list_make3(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(self.pg_list_make3(a, b, c)?)
    }

    #[inline]
    fn query_info(&self, q: u64) -> Result<QueryInfo, Self::Error> {
        let r = self.read_query(q)?;
        Ok(QueryInfo {
            flags: r[0],
            rtable: r[1],
            jointree: r[2],
            target_list: r[3],
        })
    }

    #[inline]
    fn rte_info(&self, rte: u64) -> Result<RteInfo, Self::Error> {
        let r = self.read_rte(rte)?;
        Ok(RteInfo {
            raw: r[0],
            relid: r[1],
            ctelevelsup: r[2] as u32,
            perminfoindex: r[3] as u32,
        })
    }

    #[inline]
    fn rt_fetch(&self, rti: u32, rtable: u64) -> Result<u64, Self::Error> {
        self.list_nth(rtable, (rti - 1) as usize)
    }

    #[inline]
    fn var_info(&self, v: u64) -> Result<VarInfo, Self::Error> {
        let r = self.read_var(v)?;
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
        let r = self.read_const(c)?;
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
        let r = self.read_op(op)?;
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
        let r = self.read_tle(tle)?;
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
        Ok(self.expr_equal(a, b)? != 0)
    }

    #[inline]
    fn copy_obj(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(self.expr_copy(a)?)
    }

    #[inline]
    fn ands_implicit(&self, e: u64) -> Result<u64, Self::Error> {
        Ok(self.expr_ands_implicit(e)?)
    }

    #[inline]
    fn ands_explicit(&self, l: u64) -> Result<u64, Self::Error> {
        Ok(self.expr_ands_explicit(l)?)
    }

    #[inline]
    fn and_qual(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.expr_and_qual(a, b)?)
    }

    #[inline]
    fn is_volatile(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(self.expr_volatile(a)? != 0)
    }

    #[inline]
    fn vars_of_level(&self, a: u64, lvl: u64) -> Result<bool, Self::Error> {
        Ok(self.expr_vars_lvl(a, lvl)? != 0)
    }

    #[inline]
    fn aggs_of_level(&self, a: u64, lvl: u64) -> Result<bool, Self::Error> {
        Ok(self.expr_aggs_lvl(a, lvl)? != 0)
    }

    #[inline]
    fn has_sublink(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(self.expr_has_sublink(a)? != 0)
    }

    #[inline]
    fn may_raise(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(self.expr_may_raise(a)? != 0)
    }

    #[inline]
    fn check_interrupts(&self) -> Result<(), Self::Error> {
        let _ = self.expr_check_int()?;
        Ok(())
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
        Ok(self.build_var(
            (varno as u64) | ((attno as u64) << 32),
            typ | (u64::from(typmod as u32) << 32),
            coll,
        )?)
    }

    #[inline]
    fn make_null_like(&self, expr: u64) -> Result<u64, Self::Error> {
        let (t, m, c) = self.expr_type_info(expr)?;
        Ok(self.build_const_null(t | (u64::from(m as u32) << 32), c)?)
    }

    #[inline]
    fn ext0(&self, op: u32, a: u64, b: u64, c: u64, d: i32) -> Result<[u64; 4], Self::Error> {
        self.ext(op, a, b, c, d, &[], &[])
    }

    #[inline]
    fn ext1(&self, op: u32, a: u64, d: i32) -> Result<u64, Self::Error> {
        Ok(self.ext(op, a, 0, 0, d, &[], &[])?[0])
    }

    #[inline]
    fn ext2(&self, op: u32, a: u64, b: u64, d: i32) -> Result<u64, Self::Error> {
        Ok(self.ext(op, a, b, 0, d, &[], &[])?[0])
    }

    #[inline]
    fn ext3(&self, op: u32, a: u64, b: u64, c: u64, d: i32) -> Result<u64, Self::Error> {
        Ok(self.ext(op, a, b, c, d, &[], &[])?[0])
    }
}

impl<H: PlanTailHost + ?Sized> PlanTailExt for H {}

/// Mutates direct children of `node` via `expression_tree_mutator`, passing each child through `f`.
pub(crate) fn mutate_kids<H: PlanTailHost>(
    h: &H,
    node: u64,
    skip_const: u64,
    mut f: impl FnMut(u64) -> Result<u64, H::Error>,
) -> Result<u64, H::Error> {
    let kids = h.walk_children(node, 1, skip_const)?;
    let mut local = [0; 8];
    let mut wide;
    let out = if kids.len() <= local.len() {
        &mut local[..kids.len()]
    } else {
        wide = vec![0; kids.len()];
        &mut wide[..]
    };
    for (slot, k) in out.iter_mut().zip(kids) {
        *slot = f(k)?;
    }
    h.mutate_children(node, out)
}

/// Walks a `UNION ALL` `SetOperationStmt` tree and collects `(rti, subquery)` pairs for each arm.
pub(crate) fn collect_union_all_arms<H: PlanTailHost>(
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
            let rti = h.read_rtref(node)?[0] as u32;
            let rte = h.rt_fetch(rti, rtable)?;
            let ri = h.rte_info(rte)?;
            if ri.kind() != PT_RK_SUBQUERY || (rej_sb && ri.flag(PT_RF_SEC_BARRIER)) {
                return Ok(false);
            }
            let sub = h.read_rte_source(rte)?[0];
            if !arm_ok(sub)? {
                return Ok(false);
            }
            out.push((rti, sub));
            Ok(true)
        }
        PT_TAG_SETOP => {
            let so = h.read_setop(node)?;
            Ok((so[0] & 0xFF) == 1
                && (so[0] >> 8) != 0
                && collect_union_all_arms(h, rtable, so[1], max_arms, rej_sb, out, arm_ok)?
                && collect_union_all_arms(h, rtable, so[2], max_arms, rej_sb, out, arm_ok)?)
        }
        _ => Ok(false),
    }
}
