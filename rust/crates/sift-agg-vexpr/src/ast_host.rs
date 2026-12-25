//! Shared safe PG AST/planner host trait and node-tag constants used by
//! `lateral_keys_ops`, `jsonb_check_ops`, `jsonb_order_ops`, `jsonb_exact_ops`,
//! and `lateral_memo_ops`.
//!
//! 100% `#![forbid(unsafe_code)]`.

/// Opaque PG pointer handle (`0` = NULL / NIL).
pub type PgPtr = u64;

/// Compact node kind tags returned by `PgAstHost::expr_kind`.
pub const EK_OTHER: u32 = 0;
pub const EK_VAR: u32 = 1;
pub const EK_CONST: u32 = 2;
pub const EK_OP: u32 = 3;
pub const EK_FUNC: u32 = 4;
pub const EK_BOOL_AND: u32 = 5;
pub const EK_BOOL_OR: u32 = 6;
pub const EK_BOOL_NOT: u32 = 7;
pub const EK_NULLTEST: u32 = 8;
pub const EK_COERCE_IO: u32 = 9;
pub const EK_CASE: u32 = 10;
pub const EK_COALESCE: u32 = 11;
pub const EK_MINMAX: u32 = 12;
pub const EK_ROWCMP: u32 = 13;
pub const EK_JSONEXPR: u32 = 14;
pub const EK_AGGREF: u32 = 15;
pub const EK_FIELDSELECT: u32 = 16;
pub const EK_NULLIF: u32 = 17;
pub const EK_SCALAR_ARRAY: u32 = 18;
pub const EK_QUERY: u32 = 19;
pub const EK_RTE: u32 = 20;
pub const EK_SUBPLAN: u32 = 21;
pub const EK_PARAM: u32 = 22;
pub const EK_PHV: u32 = 23;
pub const EK_BOOLEANTEST: u32 = 24;
pub const EK_SUBLINK: u32 = 25;
pub const EK_WINDOWFUNC: u32 = 26;

/// `RTEKind` tags.
pub const RTEK_RELATION: u32 = 0;
pub const RTEK_SUBQUERY: u32 = 1;
pub const RTEK_JOIN: u32 = 2;
pub const RTEK_FUNCTION: u32 = 3;
pub const RTEK_TABLEFUNC: u32 = 4;
pub const RTEK_VALUES: u32 = 5;
pub const RTEK_CTE: u32 = 6;
pub const RTEK_OTHER: u32 = 99;

/// Common PostgreSQL built-in OIDs.
pub const OID_BOOL: u32 = 16;
pub const OID_INT8: u32 = 20;
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_TEXT: u32 = 25;
pub const OID_JSON: u32 = 114;
pub const OID_FLOAT4: u32 = 700;
pub const OID_FLOAT8: u32 = 701;
pub const OID_UNKNOWN: u32 = 705;
pub const OID_TEXTARRAY: u32 = 1009;
pub const OID_VARCHAR: u32 = 1043;
pub const OID_NUMERIC: u32 = 1700;
pub const OID_JSONB: u32 = 3802;
pub const OID_JSONPATH: u32 = 4072;
pub use sift_abi::pg::FIRST_NORMAL_OID;

/// Common PostgreSQL `fmgroids.h` function OIDs (stable built-in catalog OIDs).
pub const F_TEXTEQ: u32 = 67;
pub const F_FLOAT4PL: u32 = 204;
pub const F_FLOAT4MI: u32 = 205;
pub const F_FLOAT4MUL: u32 = 202;
pub const F_FLOAT4DIV: u32 = 203;
pub const F_FLOAT8PL: u32 = 218;
pub const F_FLOAT8MI: u32 = 219;
pub const F_FLOAT8MUL: u32 = 216;
pub const F_FLOAT8DIV: u32 = 217;
pub const F_FLOAT48PL: u32 = 281;
pub const F_FLOAT48MI: u32 = 282;
pub const F_FLOAT48MUL: u32 = 279;
pub const F_FLOAT48DIV: u32 = 280;
pub const F_FLOAT84PL: u32 = 285;
pub const F_FLOAT84MI: u32 = 286;
pub const F_FLOAT84MUL: u32 = 283;
pub const F_FLOAT84DIV: u32 = 284;
pub const F_FLOAT8_FLOAT4: u32 = 311;
pub const F_FLOAT4_INT2: u32 = 236;
pub const F_FLOAT4_INT4: u32 = 318;
pub const F_FLOAT4_INT8: u32 = 652;
pub const F_FLOAT8_INT2: u32 = 235;
pub const F_FLOAT8_INT4: u32 = 316;
pub const F_FLOAT8_INT8: u32 = 482;
pub const F_INT4_INT2: u32 = 313;
pub const F_INT8_INT4: u32 = 481;
pub const F_INT8_INT2: u32 = 754;
pub const F_INT8PL: u32 = 463;
pub const F_INT4_NUMERIC: u32 = 1744;
pub const F_COUNT_ANY: u32 = 2147;
pub const F_COUNT_STAR: u32 = 2803;
pub const F_SUM_INT8: u32 = 2107;
pub const F_JSON_BUILD_OBJECT_ANY: u32 = 3200;
pub const F_JSON_BUILD_OBJECT_EMPTY: u32 = 3201;
pub const F_JSONB_BUILD_OBJECT_ANY: u32 = 3273;
pub const F_JSONB_BUILD_OBJECT_EMPTY: u32 = 3274;
pub const F_JSONB_OBJECT_FIELD: u32 = 3478;
pub const F_JSONB_OBJECT_FIELD_TEXT: u32 = 3214;
pub const F_JSONB_EXTRACT_PATH_TEXT: u32 = 3940;
pub const F_JSONB_TYPEOF: u32 = 3210;
pub const F_JSONB_EXISTS: u32 = 4047;
pub const F_JSONB_EACH: u32 = 3208;
pub const F_JSONB_EACH_TEXT: u32 = 3932;
pub const F_JSONB_OBJECT_KEYS: u32 = 3931;
pub const F_JSONB_ARRAY_ELEMENTS: u32 = 3219;
pub const F_JSONB_ARRAY_ELEMENTS_TEXT: u32 = 3465;
pub const F_JSONB_TO_RECORDSET: u32 = 3491;
pub const F_JSONB_PATH_EXISTS: u32 = 4005;
pub const F_JSONB_PATH_EXISTS_OPR: u32 = 4010;
pub const F_JSONB_PATH_EXISTS_TZ: u32 = 1177;

#[derive(Copy, Clone, Debug, Default)]
pub struct VarInfo {
    pub varno: u32,
    pub varattno: i16,
    pub varlevelsup: u32,
    pub vartype: u32,
    pub vartypmod: i32,
    pub varcollid: u32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct OpOrFuncInfo {
    pub funcid: u32,
    pub opno: u32,
    pub inputcollid: u32,
    pub retset: bool,
    pub args: PgPtr,
    pub nargs: usize,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct RteInfo {
    pub kind: u32,
    pub relid: u32,
    pub lateral: bool,
    pub inh: bool,
    pub security_barrier: bool,
    pub self_reference: bool,
    pub ctelevelsup: u32,
    pub has_tablesample: bool,
    pub has_sec_quals: bool,
    pub has_rls: bool,
    pub subquery: PgPtr,
    pub functions: PgPtr,
    pub values_lists: PgPtr,
    pub joinaliasvars: PgPtr,
    pub ctename: PgPtr,
}

/// Shared safe trait over PostgreSQL AST/List/Bitmapset/Planner queries.
/// Concrete PG implementation lives in `sift_ffi::r3_apv_ffi::ast_bridge`.
pub trait PgAstHost {
    type Err;

    fn expr_kind(&mut self, n: PgPtr) -> Result<u32, Self::Err>;
    fn strip_relabel(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err>;
    fn equal_nodes(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn expr_type(&mut self, n: PgPtr) -> Result<u32, Self::Err>;
    fn base_type(&mut self, oid: u32) -> Result<u32, Self::Err>;
    fn coll_det(&mut self, collid: u32) -> Result<bool, Self::Err>;

    fn list_len(&mut self, l: PgPtr) -> Result<usize, Self::Err>;
    fn list_nth(&mut self, l: PgPtr, i: usize) -> Result<PgPtr, Self::Err>;
    fn list_nth_int(&mut self, l: PgPtr, i: usize) -> Result<i32, Self::Err>;
    fn list_nth_oid(&mut self, l: PgPtr, i: usize) -> Result<u32, Self::Err>;
    fn list_append(&mut self, l: PgPtr, p: PgPtr) -> Result<PgPtr, Self::Err>;
    fn list_append_unique_ptr(&mut self, l: PgPtr, p: PgPtr) -> Result<PgPtr, Self::Err>;
    fn list_member_ptr(&mut self, l: PgPtr, p: PgPtr) -> Result<bool, Self::Err>;
    fn list_concat(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err>;
    fn list_copy(&mut self, l: PgPtr) -> Result<PgPtr, Self::Err>;
    fn list_copy_tail(&mut self, l: PgPtr, skip: usize) -> Result<PgPtr, Self::Err>;
    fn list_cons(&mut self, p: PgPtr, l: PgPtr) -> Result<PgPtr, Self::Err>;
    fn list_free(&mut self, l: PgPtr) -> Result<(), Self::Err>;

    fn var_info(&mut self, v: PgPtr) -> Result<VarInfo, Self::Err>;
    fn op_or_func_info(&mut self, n: PgPtr) -> Result<OpOrFuncInfo, Self::Err>;
    fn not_arg(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err>;
    fn bool_args(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err>;
    fn nulltest_info(&mut self, n: PgPtr) -> Result<(bool, bool, PgPtr), Self::Err>;
    fn const_text_eq(&mut self, n: PgPtr, want: &str) -> Result<bool, Self::Err>;
    fn const_is_empty_jsonb(&mut self, n: PgPtr) -> Result<bool, Self::Err>;
    fn str_val_eq(&mut self, str_node: PgPtr, want: &str) -> Result<bool, Self::Err>;
    fn cstr_eq(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn cstr_eq_str(&mut self, p: PgPtr, want: &str) -> Result<bool, Self::Err>;
    fn doc_chain(&mut self, expr: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err>;

    fn query_rtable(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err>;
    fn query_tlist(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err>;
    fn query_ctelist(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err>;
    fn query_has_setops(&mut self, q: PgPtr) -> Result<bool, Self::Err>;
    fn query_has_sublinks(&mut self, q: PgPtr) -> Result<bool, Self::Err>;
    fn rte_info(&mut self, root: PgPtr, rte: PgPtr) -> Result<RteInfo, Self::Err>;
    fn rtf_single_funcexpr(&mut self, functions: PgPtr) -> Result<PgPtr, Self::Err>;
    fn cte_info(&mut self, cte: PgPtr) -> Result<(PgPtr, bool, PgPtr), Self::Err>;
    fn tle_by_resno(&mut self, tlist: PgPtr, resno: i16) -> Result<(bool, PgPtr), Self::Err>;
    fn rte_clear_functions(&mut self, rte: PgPtr) -> Result<(), Self::Err>;
}

/// Finds a non-recursive CTE's `Query*` by name in `qowner->cteList`.
pub fn find_nonrec_cte_query<H: PgAstHost>(
    h: &mut H,
    qowner: PgPtr,
    ctename: PgPtr,
) -> Result<PgPtr, H::Err> {
    let ctes = h.query_ctelist(qowner)?;
    let n = h.list_len(ctes)?;
    for i in 0..n {
        let cte = h.list_nth(ctes, i)?;
        let (name, recursive, q) = h.cte_info(cte)?;
        if !recursive && q != 0 && h.cstr_eq(name, ctename)? {
            return Ok(q);
        }
    }
    Ok(0)
}

/// Resolves `v` against `stack` (updating `stack` to `v`'s level) and returns `(rte, RteInfo, VarInfo)`.
pub fn resolve_var_rte_info<H: PgAstHost>(
    h: &mut H,
    v: PgPtr,
    stack: &mut PgPtr,
) -> Result<Option<(PgPtr, RteInfo, VarInfo)>, H::Err> {
    if v == 0 {
        return Ok(None);
    }
    let rte = crate::jsonb_check_ops::resolve_var_level_rte(h, v, stack)?;
    if rte == 0 {
        return Ok(None);
    }
    let rinfo = h.rte_info(0, rte)?;
    let vi = h.var_info(v)?;
    Ok(Some((rte, rinfo, vi)))
}
