//! Scope planning, costing, routing and AST rewrites.

pub mod cube_dim_engine;
pub mod path_engine;
pub mod rewrite_keyrels;
pub mod route_engine;
pub mod route_share;
pub mod spec_codec;

pub trait ScopeHost {
    type Error;

    fn node_tag(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn slist_len(&self, l: u64) -> Result<i32, Self::Error>;
    fn slist_nth(&self, l: u64, i: i32) -> Result<u64, Self::Error>;
    fn slist_nth_int(&self, l: u64, i: i32) -> Result<i32, Self::Error>;
    fn slist_append(&self, l: u64, p: u64) -> Result<u64, Self::Error>;
    fn slist_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn slist_member_int(&self, l: u64, x: i32) -> Result<bool, Self::Error>;
    fn slist_free(&self, l: u64) -> Result<(), Self::Error>;
    fn slist_make1_int(&self, x: i32) -> Result<u64, Self::Error>;
    fn sbms_next(&self, b: u64, prev: i32) -> Result<i32, Self::Error>;
    fn sbms_has(&self, b: u64, x: i32) -> Result<bool, Self::Error>;
    fn sbms_overlap(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn sbms_free(&self, b: u64) -> Result<(), Self::Error>;
    fn sbms_count(&self, b: u64) -> Result<i32, Self::Error>;
    fn sbms_del(&self, b: u64, x: i32) -> Result<u64, Self::Error>;
    fn sbms_copy(&self, b: u64) -> Result<u64, Self::Error>;
    fn sbms_empty(&self, b: u64) -> Result<bool, Self::Error>;
    fn variable(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error>;
    fn constant(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error>;
    fn expression(&self, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error>;
    fn node_fields(&self, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error>;
    fn query_fields(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error>;
    fn range_table(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error>;
    fn relation(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error>;
    fn equivalence(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error>;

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
pub(crate) const SN_FROMEXPR: i32 = 13;
pub(crate) const SN_OPEXPR: i32 = 1;
pub(crate) const SN_PARAM: i32 = 20;
pub(crate) const SN_SCALAR_ARRAY_OP: i32 = 15;
pub(crate) const SN_SUBLINK: i32 = 16;
pub(crate) const SN_TLE: i32 = 11;

/// PostgreSQL built-in type OIDs used across scope planner modules.
pub const OID_INT8: u32 = 20;
pub const OID_INT2: u32 = 21;
pub const OID_INT4: u32 = 23;
pub const BT_LESS_EQUAL: i32 = 2;
pub const BT_EQUAL: i32 = 3;

/// B-tree strategy numbers + Sift not-equal strategy (`AGG_CMP_NE`).

/// Bound strategy flag requiring UTC session timezone.

/// Scope layout & spec capacity limits matching `sift-abi` & `ops.h`.
pub(crate) const LAYOUT_MEAS_CAP: usize = 128;
pub(crate) const LAYOUT_LC_STR_CAP: usize = 3;
pub(crate) const MAX_BIN_BANDS: usize = 6;
pub(crate) const MAX_LC_FILTERS: usize = 16;
pub(crate) const LOOKUP_MAX_KEYS: usize = 8;

/// Filter clause flags matching `sift-abi`.

/// Aggregate kinds matching `SiftAggKind` in `src/agg/engine.h`.

/// List-cube filter opcodes matching `ScopeLcFilterOp`.
pub const LC_FLT_EQ: u8 = 0;

/// Node tags returned by `SP_TAG`.
pub(crate) const ST_NULL: u64 = 0;
pub const ST_VAR: u64 = 1;
pub const ST_CONST: u64 = 2;
pub const ST_OPEXPR: u64 = 3;
pub const ST_SCALAR_ARRAY_OP: u64 = 5;
pub const ST_BOOLEXPR: u64 = 7;
pub const ST_SUBLINK: u64 = 8;
pub const ST_PARAM: u64 = 9;
pub const ST_AGGREF: u64 = 21;
pub const ST_LIST: u64 = 28;
pub const ST_JOINEXPR: u64 = 32;
pub const ST_FROMEXPR: u64 = 33;
pub const ST_RTREF: u64 = 34;
pub(crate) const ST_CUSTOMPATH: u64 = 35;
pub(crate) const ST_GATHERPATH: u64 = 36;

/// Subops for `SP_EXPR`.
pub(crate) const SE_TYPE_MOD_COLL: i32 = 0;
pub(crate) const SE_EQUAL: i32 = 1;
pub(crate) const SE_ANDS_IMPLICIT: i32 = 3;
pub(crate) const SE_ANDS_EXPLICIT: i32 = 4;
pub(crate) const SE_CONTAIN_VAR: i32 = 6;
pub(crate) const SE_CONTAIN_VOLATILE: i32 = 7;
pub(crate) const SE_CONTAIN_SUBPLANS: i32 = 8;
pub(crate) const SE_CONTAIN_VARS_LVL1: i32 = 9;
pub(crate) const SE_ELEM_ARRAY_TYPE: i32 = 21;
pub(crate) const SE_PLAIN_VAR: i32 = 26;

/// Integer type predicate shared across scope planner modules.
pub(crate) const fn is_int_type(t: u32) -> bool {
    t == OID_INT2 || t == OID_INT4 || t == OID_INT8
}

pub trait ScopeHostExt: ScopeHost {
    /// Equivalence class `i` of `ecs` as `(class, flags, members)`.
    fn eclass(&self, ecs: u64, i: i32) -> Result<(u64, u64, u64), Self::Error> {
        let ec = self.slist_nth(ecs, i)?;
        let [flags, members, ..] = self.sec(ec, 0)?;
        Ok((ec, flags, members))
    }

    fn stag(&self, n: u64) -> Result<u64, Self::Error> {
        Ok(if n == 0 { ST_NULL } else { self.node_tag(n, 0)?[0] })
    }

    fn strip_relabel(&self, n: u64) -> Result<(u64, u64), Self::Error> {
        if n == 0 {
            return Ok((ST_NULL, 0));
        }
        let r = self.node_tag(n, 1)?;
        Ok((r[0], r[1]))
    }

    fn svar(&self, v: u64) -> Result<[u64; 4], Self::Error> {
        self.variable(v, 0)
    }

    fn svar_type(&self, v: u64) -> Result<[u64; 4], Self::Error> {
        self.variable(v, 1)
    }

    fn sconst(&self, c: u64) -> Result<[u64; 4], Self::Error> {
        self.constant(c, 0)
    }

    fn sexpr_eq(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.expression(a, b, SE_EQUAL)?[0] != 0)
    }

    fn sexpr_type(&self, n: u64) -> Result<(u32, i32, u32), Self::Error> {
        let r = self.expression(n, 0, SE_TYPE_MOD_COLL)?;
        Ok((r[0] as u32, r[1] as i32, r[2] as u32))
    }

    fn sexpr_bool(&self, sub: i32, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.expression(a, b, sub)?[0] != 0)
    }

    fn sexpr_u64(&self, sub: i32, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.expression(a, b, sub)?[0])
    }

    fn snode(&self, n: u64, kind: i32) -> Result<[u64; 4], Self::Error> {
        self.node_fields(n, 0, kind)
    }

    fn squery(&self, q: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.query_fields(q, which)
    }

    fn srte(&self, rte: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.range_table(rte, which)
    }

    fn srel(&self, rel: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.relation(rel, which)
    }

    fn sec(&self, ec: u64, which: i32) -> Result<[u64; 4], Self::Error> {
        self.equivalence(ec, which)
    }

    sift_host::pg_list_default_methods!(ext_methods);

    fn slist_items(&self, l: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        let n = self.slist_len(l)?.max(0) as usize;
        sift_host::StackVec::try_from_fn(n, |i| self.slist_nth(l, i as i32))
    }

    fn slist_pair(&self, l: u64) -> Result<Option<(u64, u64)>, Self::Error> {
        if self.slist_len(l)? != 2 {
            return Ok(None);
        }
        Ok(Some((self.slist_nth(l, 0)?, self.slist_nth(l, 1)?)))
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
        for child in h.slist_items(fe[0])? {
            if !flatten_join_tree(h, child, rtis, quals, on_join)? {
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
