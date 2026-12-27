//! Generic safe-Rust PG AST host trait (`#![forbid(unsafe_code)]`) shared by
//! the CTE read/left/series and lateral-inline engines.
//!
//! All PostgreSQL reads/calls run on the C side inside `SIFT_HOST_TRY` via one
//! shared generic callback (`sift_cte_pg_cb` in `cte_read_left.c`), plus an
//! optional file-local extension callback for module-specific calls.

/// Generic PG AST opcodes (`sift_cte_pg_cb`).
pub const PG_TAG: u32 = 1;
pub const PG_LIST: u32 = 2;
pub(crate) const PG_BMS: u32 = 3;
pub const PG_QUERY: u32 = 4;
pub(crate) const PG_RTE: u32 = 5;
pub(crate) const PG_CTE: u32 = 6;
pub const PG_FIELDS: u32 = 7;
pub const PG_EXPR: u32 = 8;

/// Node tag codes returned by `PG_TAG` (`out[0]`).
pub(crate) const TAG_NULL: u64 = 0;
pub const TAG_VAR: u64 = 3;
pub const TAG_CONST: u64 = 4;
pub const TAG_FROM: u64 = 6;
pub const TAG_JOIN: u64 = 7;
pub const TAG_REF: u64 = 8;
pub(crate) const TAG_SETOP: u64 = 9;
pub const TAG_OP: u64 = 10;
pub const TAG_NULLTEST: u64 = 11;
pub(crate) const TAG_FUNC: u64 = 12;
pub(crate) const TAG_DISTINCT: u64 = 13;
pub(crate) const TAG_NOT: u64 = 14;
pub(crate) const TAG_LIST: u64 = 16;

pub(crate) const RK_VALUES: u64 = 1;
pub(crate) const RK_SUBQUERY: u64 = 2;
pub(crate) const RK_CTE: u64 = 3;
pub(crate) const RK_FUNCTION: u64 = 4;
pub(crate) const RK_RELATION: u64 = 5;
pub(crate) const RK_GROUP: u64 = 6;

/// RTE boolean flags in `PG_RTE` (`out[0]`).
pub(crate) const RF_LATERAL: u64 = 1 << 4;
pub(crate) const RF_HAS_SEC: u64 = 1 << 5;
pub(crate) const RF_SELF_REF: u64 = 1 << 6;
pub(crate) const RF_VALUES_NONEMPTY: u64 = 1 << 7;
pub(crate) const RF_SEC_BARRIER: u64 = 1 << 8;

/// Subops for `PG_EXPR`.
pub const EX_EQUAL: i32 = 0;
pub(crate) const EX_FOLD_SPINE: i32 = 1;
pub const EX_ANDS_IMPLICIT: i32 = 2;
pub(crate) const EX_PULL_VARS: i32 = 3;
pub(crate) const EX_PULL_VARNOS: i32 = 4;
pub(crate) const EX_RELIDS_JT: i32 = 5;
pub(crate) const EX_GET_TLE: i32 = 6;
pub(crate) const EX_VOLATILE: i32 = 7;
pub(crate) const EX_REPLACES: i32 = 8;
pub(crate) const EX_OUTER_REF: i32 = 9;
pub const EX_MAY_RAISE: i32 = 10;
pub(crate) const EX_CONTAIN_VAR: i32 = 11;
pub const EX_CONTAIN_LVL0: i32 = 12;
pub(crate) const EX_UNNULLABLE: i32 = 13;
pub(crate) const EX_QUAL_RAISE: i32 = 14;
pub(crate) const EX_EXPR_RAISE: i32 = 15;
pub(crate) const EX_SORTS_RAISE: i32 = 16;
pub(crate) const EX_CTE_RAISE: i32 = 17;
pub(crate) const EX_FOLD_DEPTH: i32 = 18;
pub(crate) const EX_HAS_SUBLINK: i32 = 19;
pub(crate) const EX_NONSTRICT: i32 = 20;
pub(crate) const EX_VARS_LVL: i32 = 21;
pub(crate) const EX_CTE_INLINED: i32 = 22;

/// Safe Rust host trait backed by `sift_cte_pg_cb` + an optional module-local callback.
pub trait PgAstHost {
    type Error;

    /// Calls the shared generic PG AST callback (`op in 1..=8`).
    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error>;

    /// Calls the module-local extension callback (`op >= 100`).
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

/// Convenience wrappers over [`PgAstHost`].
pub(crate) trait PgAstExt: PgAstHost {
    fn tag(&self, n: u64) -> Result<u64, Self::Error> {
        Ok(if n == 0 {
            TAG_NULL
        } else {
            self.pg(PG_TAG, n, 0, 0)?[0]
        })
    }

    fn unwrap_relabel(&self, n: u64) -> Result<(u64, u64), Self::Error> {
        if n == 0 {
            return Ok((TAG_NULL, 0));
        }
        let r = self.pg(PG_TAG, n, 1, 0)?;
        Ok((r[0], r[1]))
    }

    fn list_len(&self, l: u64) -> Result<i32, Self::Error> {
        Ok(if l == 0 {
            0
        } else {
            self.pg(PG_LIST, l, 0, -1)?[0] as i32
        })
    }

    fn list_nth(&self, l: u64, i: i32) -> Result<u64, Self::Error> {
        Ok(self.pg(PG_LIST, l, 0, i)?[0])
    }

    fn list_append(&self, l: u64, p: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PG_LIST, l, p, -2)?[0])
    }

    fn list_free(&self, l: u64) -> Result<(), Self::Error> {
        if l != 0 {
            let _ = self.pg(PG_LIST, l, 0, -3)?;
        }
        Ok(())
    }

    fn bms_has(&self, b: u64, x: i32) -> Result<bool, Self::Error> {
        Ok(b != 0 && self.pg(PG_BMS, b, x as u64, 1)?[0] != 0)
    }

    fn bms_overlap(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(a != 0 && b != 0 && self.pg(PG_BMS, a, b, 3)?[0] != 0)
    }

    fn bms_free(&self, b: u64) -> Result<(), Self::Error> {
        if b != 0 {
            let _ = self.pg(PG_BMS, b, 0, 5)?;
        }
        Ok(())
    }

    fn qinfo(&self, q: u64) -> Result<[u64; 4], Self::Error> {
        if q == 0 {
            Ok([0; 4])
        } else {
            self.pg(PG_QUERY, q, 0, 0)
        }
    }

    fn qinfo2(&self, q: u64) -> Result<[u64; 4], Self::Error> {
        if q == 0 {
            Ok([0; 4])
        } else {
            self.pg(PG_QUERY, q, 0, 1)
        }
    }

    fn rt_fetch(&self, q: u64, rti: i32) -> Result<Option<[u64; 4]>, Self::Error> {
        if q == 0 || rti < 1 {
            return Ok(None);
        }
        let rt = self.qinfo(q)?[1];
        let len = self.list_len(rt)?;
        if rti > len {
            return Ok(None);
        }
        let rte = self.list_nth(rt, rti - 1)?;
        Ok(Some(self.pg(PG_RTE, rte, 0, 0)?))
    }

    fn expr_bool(&self, sub: i32, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(self.pg(PG_EXPR, a, b, sub)?[0] != 0)
    }

    fn expr_u64(&self, sub: i32, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(self.pg(PG_EXPR, a, b, sub)?[0])
    }

    fn cte_inlined(&self, cte: u64) -> Result<bool, Self::Error> {
        self.expr_bool(EX_CTE_INLINED, cte, 0)
    }

    fn fold_spine(&self, n: u64) -> Result<Option<u64>, Self::Error> {
        let r = self.pg(PG_EXPR, n, 0, EX_FOLD_SPINE)?;
        Ok((r[0] != 0).then_some(r[1]))
    }
}

impl<T: PgAstHost> PgAstExt for T {}
