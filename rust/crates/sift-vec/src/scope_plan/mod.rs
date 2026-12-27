//! Safe-Rust planner engines, interval math, spec codec, costing, routing, and
//! AST walkers for `src/agg/scope/{cover,dim_expr,host,key_rels,keys,list_cube,
//! path,periods,periods_case,rewrite,route_match,route_plan,spec}.c`.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) driven via the shared [`ScopeHost`]
//! callback bridge in `src/agg/scope/host.c` (`sift_scope_pg_cb`) and thin C-ABI
//! shims in `sift-ffi::f2f_scope_unnest_ffi`.

pub mod cover_engine;
pub mod cube_dim_engine;
pub mod keys_engine;
pub mod path_engine;
pub mod periods_case_engine;
pub mod periods_engine;
pub mod periods_math;
pub mod rewrite_keyrels;
pub mod route_engine;
pub mod route_share;
pub mod spec_codec;

pub trait ScopeHost {
    type Error;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error>;

    #[allow(clippy::too_many_arguments)]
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

pub(crate) const SN_AGGREF: i32 = 17;
pub(crate) const SN_BOOLEXPR: i32 = 6;
pub(crate) const SN_CASEEXPR: i32 = 4;
pub(crate) const SN_CASEWHEN: i32 = 5;
pub(crate) const SN_FROMEXPR: i32 = 13;
pub(crate) const SN_FUNCEXPR: i32 = 2;
pub(crate) const SN_NULLTEST: i32 = 7;
pub(crate) const SN_OPEXPR: i32 = 1;
pub(crate) const SN_PARAM: i32 = 20;
pub(crate) const SN_RESTRICTINFO: i32 = 12;
pub(crate) const SN_SCALAR_ARRAY_OP: i32 = 15;
pub(crate) const SN_SUBLINK: i32 = 16;
pub(crate) const SN_TLE: i32 = 11;

/// PostgreSQL built-in type OIDs used across scope planner modules.
pub const OID_BOOL: u32 = 16;
pub const OID_INT8: u32 = 20;
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const OID_TEXT: u32 = 25;
pub const OID_JSON: u32 = 114;
pub const OID_UNKNOWN: u32 = 705;
pub(crate) const OID_TEXTARRAY: u32 = 1009;
pub const OID_VARCHAR: u32 = 1043;
pub const OID_DATE: u32 = 1082;
pub const OID_TIMESTAMP: u32 = 1114;
pub const OID_TIMESTAMPTZ: u32 = 1184;
pub(crate) const OID_INTERVAL: u32 = 1186;
pub(crate) const OID_CSTRING: u32 = 2275;
pub const OID_UUID: u32 = 2950;
pub const OID_JSONB: u32 = 3802;

/// B-tree strategy numbers + Sift not-equal strategy (`AGG_CMP_NE`).
pub const BT_LESS: i32 = 1;
pub const BT_LESS_EQUAL: i32 = 2;
pub const BT_EQUAL: i32 = 3;
pub const BT_GREATER_EQUAL: i32 = 4;
pub(crate) const BT_GREATER: i32 = 5;
pub const STRATEGY_NE: i32 = 6;

/// Bound strategy flag requiring UTC session timezone.
pub const BOUND_FLAG_UTC_ONLY: i32 = 0x100;

/// Scope layout & spec capacity limits matching `sift-abi` & `ops.h`.
pub(crate) const LAYOUT_MEAS_CAP: usize = 128;
pub(crate) const LAYOUT_LC_STR_CAP: usize = 3;
pub(crate) const MAX_BIN_BANDS: usize = 6;
pub(crate) const MAX_LC_FILTERS: usize = 16;
pub(crate) const LOOKUP_MAX_KEYS: usize = 8;
pub(crate) const TOPK_MAX_KEYS: i32 = 64;

pub const COL_KEYS: i32 = -3;
pub(crate) const COL_KIND_PERIOD: i32 = 4;
pub(crate) const COL_KIND_COUNT: i32 = 8;

/// Computes `scope_col_slot(kind, idx)`.
pub(crate) const fn scope_col_slot(kind: i32, idx: i32) -> i32 {
    -6 - kind - idx * COL_KIND_COUNT
}

/// Filter clause flags matching `sift-abi`.
pub(crate) const FCLAUSE_DIST_DIM: i32 = 0x0400;
pub const FCLAUSE_DIST_NOTNULL: i32 = 0x0800;

/// Aggregate kinds matching `SiftAggKind` in `src/agg/engine.h`.
pub(crate) const AGG_COUNT_STAR: i32 = 0;
pub const AGG_COUNT: i32 = 1;
pub(crate) const AGG_SUM: i32 = 2;
pub(crate) const AGG_AVG: i32 = 3;
pub(crate) const AGG_MIN: i32 = 4;
pub(crate) const AGG_MAX: i32 = 5;
pub const AGG_COUNT_DISTINCT: i32 = 6;

/// List-cube filter opcodes matching `ScopeLcFilterOp`.
pub const LC_FLT_EQ: u8 = 0;
pub const LC_FLT_NE: u8 = 1;
pub(crate) const LC_FLT_IS_NULL: u8 = 2;
pub(crate) const LC_FLT_IS_NOT_NULL: u8 = 3;

/// Shared `sift_scope_pg_cb` primary opcodes.
pub(crate) const SP_TAG: u32 = 1;
pub const SP_LIST: u32 = 2;
pub(crate) const SP_BMS: u32 = 3;
pub(crate) const SP_VAR: u32 = 4;
pub(crate) const SP_CONST: u32 = 5;
pub(crate) const SP_EXPR: u32 = 6;
pub const SP_NODE: u32 = 7;
pub(crate) const SP_QUERY: u32 = 8;
pub(crate) const SP_RTE: u32 = 9;
pub(crate) const SP_REL: u32 = 10;
pub(crate) const SP_EC: u32 = 11;
pub(crate) const SP_PLAN: u32 = 12;

/// Node tags returned by `SP_TAG`.
pub(crate) const ST_NULL: u64 = 0;
pub(crate) const ST_VAR: u64 = 1;
pub(crate) const ST_CONST: u64 = 2;
pub(crate) const ST_OPEXPR: u64 = 3;
pub(crate) const ST_FUNCEXPR: u64 = 4;
pub(crate) const ST_SCALAR_ARRAY_OP: u64 = 5;
pub(crate) const ST_NULLTEST: u64 = 6;
pub(crate) const ST_BOOLEXPR: u64 = 7;
pub(crate) const ST_SUBLINK: u64 = 8;
pub(crate) const ST_PARAM: u64 = 9;
pub(crate) const ST_CASEEXPR: u64 = 10;
pub(crate) const ST_CASEWHEN: u64 = 11;
pub(crate) const ST_COERCE_IO: u64 = 12;
pub(crate) const ST_COALESCE: u64 = 13;
pub(crate) const ST_RELABEL: u64 = 14;
pub(crate) const ST_BOOLTEST: u64 = 15;
pub(crate) const ST_CASETEST: u64 = 16;
pub(crate) const ST_DISTINCT: u64 = 17;
pub(crate) const ST_NULLIF: u64 = 18;
pub(crate) const ST_SUBPLAN: u64 = 19;
pub(crate) const ST_ALT_SUBPLAN: u64 = 20;
pub(crate) const ST_AGGREF: u64 = 21;
pub(crate) const ST_WINDOWFUNC: u64 = 22;
pub(crate) const ST_GROUPINGFUNC: u64 = 23;
pub(crate) const ST_PHV: u64 = 24;
pub(crate) const ST_CURRENTOF: u64 = 25;
pub(crate) const ST_NEXTVALUE: u64 = 26;
pub(crate) const ST_QUERY: u64 = 27;
pub(crate) const ST_LIST: u64 = 28;
pub(crate) const ST_INT_OID_XID_LIST: u64 = 29;
pub(crate) const ST_ARRAYEXPR: u64 = 30;
pub(crate) const ST_SUBSCRIPTING: u64 = 31;
pub(crate) const ST_JOINEXPR: u64 = 32;
pub(crate) const ST_FROMEXPR: u64 = 33;
pub(crate) const ST_RTREF: u64 = 34;
pub(crate) const ST_CUSTOMPATH: u64 = 35;
pub(crate) const ST_GATHERPATH: u64 = 36;

/// Subops for `SP_EXPR`.
pub(crate) const SE_TYPE_MOD_COLL: i32 = 0;
pub(crate) const SE_EQUAL: i32 = 1;
pub(crate) const SE_ANDS_IMPLICIT: i32 = 3;
pub(crate) const SE_ANDS_EXPLICIT: i32 = 4;
pub(crate) const SE_PULL_VARNOS: i32 = 5;
pub(crate) const SE_CONTAIN_VAR: i32 = 6;
pub(crate) const SE_CONTAIN_VOLATILE: i32 = 7;
pub(crate) const SE_CONTAIN_SUBPLANS: i32 = 8;
pub(crate) const SE_CONTAIN_VARS_LVL1: i32 = 9;
pub(crate) const SE_RETURNS_SET: i32 = 10;
pub(crate) const SE_IS_AND: i32 = 11;
pub(crate) const SE_IS_OR: i32 = 12;
pub(crate) const SE_COLL_DET: i32 = 13;
pub(crate) const SE_NODE_COLLS_DET: i32 = 14;
pub(crate) const SE_EXPR_MAY_RAISE: i32 = 15;
pub(crate) const SE_NODE_QUIET: i32 = 16;
pub(crate) const SE_HAS_PARAM: i32 = 17;
pub(crate) const SE_OPCODE: i32 = 19;
pub(crate) const SE_COMMUTATOR: i32 = 20;
pub(crate) const SE_ELEM_ARRAY_TYPE: i32 = 21;
pub(crate) const SE_TYPE_INFO: i32 = 22;
pub(crate) const SE_ACT_STRAT: i32 = 23;
pub(crate) const SE_DEF_BTREE_OPF: i32 = 24;
pub(crate) const SE_OPF_BTORDER: i32 = 25;
pub(crate) const SE_PLAIN_VAR: i32 = 26;
pub(crate) const SE_AGG_ACT_STRAT: i32 = 27;
pub(crate) const SE_FUNC_VOLATILE: i32 = 28;
pub(crate) const SE_COLL_IS_DET: i32 = 29;
pub(crate) const SE_CONTAIN_AGG_WIN: i32 = 30;
pub(crate) const SE_GUC_INDEP_IO: i32 = 31;
pub(crate) const SE_HASHABLE_DET: i32 = 33;
pub(crate) const SE_CHECK_INTERRUPTS: i32 = 34;

/// Integer type predicate shared across scope planner modules.
pub(crate) const fn is_int_type(t: u32) -> bool {
    t == OID_INT2 || t == OID_INT4 || t == OID_INT8
}

/// Convenience wrappers over [`ScopeHost`] targeting `sift_scope_pg_cb`.
pub trait ScopeHostExt: ScopeHost {
    /// Equivalence class `i` of `ecs` as `(class, flags, members)`.
    fn eclass(&self, ecs: u64, i: i32) -> Result<(u64, u64, u64), Self::Error> {
        let ec = self.slist_nth(ecs, i)?;
        let [flags, members, ..] = self.sec(ec, 0)?;
        Ok((ec, flags, members))
    }

    fn stag(&self, n: u64) -> Result<u64, Self::Error> {
        Ok(if n == 0 {
            ST_NULL
        } else {
            self.pg(SP_TAG, n, 0, 0)?[0]
        })
    }

    fn strip_relabel(&self, n: u64) -> Result<(u64, u64), Self::Error> {
        if n == 0 {
            return Ok((ST_NULL, 0));
        }
        let r = self.pg(SP_TAG, n, 1, 0)?;
        Ok((r[0], r[1]))
    }

    fn slist_len(&self, l: u64) -> Result<i32, Self::Error> {
        Ok(if l == 0 {
            0
        } else {
            self.pg(SP_LIST, l, 0, -1)?[0] as i32
        })
    }

    fn slist_nth(&self, l: u64, i: i32) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_LIST, l, 0, i)?[0])
    }

    fn slist_nth_int(&self, l: u64, i: i32) -> Result<i32, Self::Error> {
        Ok(self.pg(SP_LIST, l, 1, i)?[0] as i32)
    }

    fn slist_nth_oid(&self, l: u64, i: i32) -> Result<u32, Self::Error> {
        Ok(self.pg(SP_LIST, l, 2, i)?[0] as u32)
    }

    fn slist_append(&self, l: u64, p: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_LIST, l, p, -2)?[0])
    }

    fn slist_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_LIST, a, b, -4)?[0])
    }

    fn slist_concat_copy(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_LIST, a, b, -5)?[0])
    }

    fn slist_make1(&self, p: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_LIST, p, 0, -6)?[0])
    }

    fn slist_member(&self, l: u64, p: u64) -> Result<bool, Self::Error> {
        Ok(l != 0 && self.pg(SP_LIST, l, p, -7)?[0] != 0)
    }

    fn slist_member_int(&self, l: u64, x: i32) -> Result<bool, Self::Error> {
        Ok(l != 0 && self.pg(SP_LIST, l, x as i64 as u64, -8)?[0] != 0)
    }

    fn slist_copy(&self, l: u64) -> Result<u64, Self::Error> {
        Ok(if l == 0 {
            0
        } else {
            self.pg(SP_LIST, l, 0, -9)?[0]
        })
    }

    fn slist_free(&self, l: u64) -> Result<(), Self::Error> {
        if l != 0 {
            let _ = self.pg(SP_LIST, l, 0, -3)?;
        }
        Ok(())
    }

    fn slist_delete_ptr(&self, l: u64, p: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_LIST, l, p, -10)?[0])
    }

    fn slist_make1_int(&self, x: i32) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_LIST, x as i64 as u64, 0, -11)?[0])
    }

    fn sbms_next(&self, b: u64, prev: i32) -> Result<i32, Self::Error> {
        Ok(if b == 0 {
            -1
        } else {
            self.pg(SP_BMS, b, prev as i64 as u64, 0)?[0] as i32
        })
    }

    fn sbms_has(&self, b: u64, x: i32) -> Result<bool, Self::Error> {
        Ok(b != 0 && self.pg(SP_BMS, b, x as i64 as u64, 1)?[0] != 0)
    }

    fn sbms_add(&self, b: u64, x: i32) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_BMS, b, x as i64 as u64, 2)?[0])
    }

    fn sbms_overlap(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(a != 0 && b != 0 && self.pg(SP_BMS, a, b, 3)?[0] != 0)
    }

    fn sbms_subset(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(SP_BMS, a, b, 4)?[0] != 0)
    }

    fn sbms_free(&self, b: u64) -> Result<(), Self::Error> {
        if b != 0 {
            let _ = self.pg(SP_BMS, b, 0, 5)?;
        }
        Ok(())
    }

    fn sbms_count(&self, b: u64) -> Result<i32, Self::Error> {
        Ok(if b == 0 {
            0
        } else {
            self.pg(SP_BMS, b, 0, 6)?[0] as i32
        })
    }

    fn sbms_del(&self, b: u64, x: i32) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_BMS, b, x as i64 as u64, 7)?[0])
    }

    fn sbms_copy(&self, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_BMS, b, 0, 8)?[0])
    }

    fn sbms_union(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_BMS, a, b, 9)?[0])
    }

    fn sbms_intersect(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_BMS, a, b, 10)?[0])
    }

    fn sbms_singleton(&self, x: i32) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_BMS, x as i64 as u64, 0, 11)?[0])
    }

    fn sbms_empty(&self, b: u64) -> Result<bool, Self::Error> {
        Ok(b == 0 || self.pg(SP_BMS, b, 0, 12)?[0] != 0)
    }

    fn sbms_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(SP_BMS, a, b, 13)?[0] != 0)
    }

    fn svar(&self, v: u64) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_VAR, v, 0, 0)
    }

    fn svar_type(&self, v: u64) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_VAR, v, 0, 1)
    }

    fn sconst(&self, c: u64) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_CONST, c, 0, 0)
    }

    fn sexpr_eq(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(SP_EXPR, a, b, SE_EQUAL)?[0] != 0)
    }

    fn sexpr_type(&self, n: u64) -> Result<(u32, i32, u32), Self::Error> {
        let r = self.pg(SP_EXPR, n, 0, SE_TYPE_MOD_COLL)?;
        Ok((r[0] as u32, r[1] as i32, r[2] as u32))
    }

    fn sexpr_bool(&self, sub: i32, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(SP_EXPR, a, b, sub)?[0] != 0)
    }

    fn sexpr_u64(&self, sub: i32, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(SP_EXPR, a, b, sub)?[0])
    }

    fn snode(&self, n: u64, kind: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_NODE, n, 0, kind)
    }

    fn snode2(&self, n: u64, sub: u64, kind: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_NODE, n, sub, kind)
    }

    fn squery(&self, q: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_QUERY, q, 0, which)
    }

    fn srte(&self, rte: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_RTE, rte, 0, which)
    }

    fn srel(&self, rel: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_REL, rel, 0, which)
    }

    fn sec(&self, ec: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_EC, ec, 0, which)
    }

    fn splan(&self, p: u64, a: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.pg(SP_PLAN, p, a, which)
    }

    fn ext0(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        self.ext(op, a, b, c, &[], &[], &mut [])
    }
}

impl<T: ScopeHost> ScopeHostExt for T {}

/// Shared `FromExpr` / `RangeTblRef` / `JoinExpr` tree flattener parameterized by a
/// join-node handler closure (used by both `cover_engine` and `route_engine`).
pub(crate) fn flatten_join_tree<H: ScopeHost, F>(
    h: &H,
    n: u64,
    rtis: &mut u64,
    quals: &mut u64,
    on_join: &mut F,
) -> Result<bool, H::Error>
where
    F: FnMut(&H, [u64; 4], &mut u64, &mut u64) -> Result<bool, H::Error>,
{
    if n == 0 {
        return Ok(false);
    }
    let tag = h.stag(n)?;
    if tag == ST_RTREF {
        let rti = h.snode(n, 14)?[0] as i32;
        *rtis = h.slist_concat(*rtis, h.slist_make1_int(rti)?)?;
        return Ok(true);
    }
    if tag == ST_FROMEXPR {
        let fe = h.snode(n, 13)?;
        if fe[1] != 0 {
            let qs = h.sexpr_u64(SE_ANDS_IMPLICIT, fe[1], 0)?;
            *quals = h.slist_concat(*quals, qs)?;
        }
        let nf = h.slist_len(fe[0])?;
        for i in 0..nf {
            if !flatten_join_tree(h, h.slist_nth(fe[0], i)?, rtis, quals, on_join)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if tag == ST_JOINEXPR {
        let jf = h.snode(n, 19)?;
        return on_join(h, jf, rtis, quals);
    }
    Ok(false)
}
