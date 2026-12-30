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

/// Flags returned by `CteRead::rte_fields`.
pub(crate) const RF_LATERAL: u64 = 1 << 4;
pub(crate) const RF_HAS_SEC: u64 = 1 << 5;
pub(crate) const RF_SELF_REF: u64 = 1 << 6;
pub(crate) const RF_VALUES_NONEMPTY: u64 = 1 << 7;
pub(crate) const RF_SEC_BARRIER: u64 = 1 << 8;

pub trait CteRead {
    type Error;
    fn node_info(&self, node: u64, strip: bool) -> Result<[u64; 4], Self::Error>;
    fn len(&self, list: u64) -> Result<i32, Self::Error>;
    fn nth(&self, list: u64, index: i32) -> Result<u64, Self::Error>;
    fn append(&self, list: u64, node: u64) -> Result<u64, Self::Error>;
    fn free_list(&self, list: u64) -> Result<(), Self::Error>;
    fn bitmap_next(&self, set: u64, member: i32) -> Result<i32, Self::Error>;
    fn bitmap_has(&self, set: u64, member: i32) -> Result<bool, Self::Error>;
    fn bitmap_add(&self, set: u64, member: i32) -> Result<u64, Self::Error>;
    fn bitmap_overlap(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn free_bitmap(&self, set: u64) -> Result<(), Self::Error>;
    fn query_head(&self, q: u64) -> Result<[u64; 4], Self::Error>;
    fn query_tail(&self, q: u64) -> Result<[u64; 4], Self::Error>;
    fn rte_fields(&self, rte: u64) -> Result<[u64; 4], Self::Error>;
    fn cte_fields(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error>;
    fn range_ref(&self, a: u64) -> Result<i32, Self::Error>;
    fn from_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn join_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn set_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn target_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn var_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn const_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn operator_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn null_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn function_fields(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn join_alias(&self, a: u64) -> Result<[u64; 4], Self::Error>;
    fn range_function(&self, a: u64) -> Result<u64, Self::Error>;
    fn fold_constants(&self, node: u64, depth: i32) -> Result<[u64; 4], Self::Error>;
    fn equal(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn ands_implicit(&self, a: u64) -> Result<u64, Self::Error>;
    fn pull_vars(&self, a: u64) -> Result<u64, Self::Error>;
    fn pull_varnos(&self, a: u64) -> Result<u64, Self::Error>;
    fn relids_jt(&self, a: u64) -> Result<u64, Self::Error>;
    fn get_tle(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn volatile(&self, a: u64) -> Result<bool, Self::Error>;
    fn replaces(&self, a: u64) -> Result<bool, Self::Error>;
    fn outer_ref(&self, a: u64) -> Result<bool, Self::Error>;
    fn may_raise(&self, a: u64) -> Result<bool, Self::Error>;
    fn contain_var(&self, a: u64) -> Result<bool, Self::Error>;
    fn contain_lvl0(&self, a: u64) -> Result<bool, Self::Error>;
    fn unnullable(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn qual_raise(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn expr_raise(&self, a: u64, b: u64) -> Result<bool, Self::Error>;
    fn sorts_raise(&self, a: u64) -> Result<bool, Self::Error>;
    fn cte_raise(&self, a: u64) -> Result<bool, Self::Error>;
    fn has_sublink(&self, a: u64) -> Result<bool, Self::Error>;
    fn nonstrict(&self, a: u64) -> Result<bool, Self::Error>;
    fn vars_lvl(&self, a: u64, b: u64) -> Result<u64, Self::Error>;
    fn cte_inlined(&self, a: u64) -> Result<bool, Self::Error>;
}
pub trait PgAstHost {
    type Error;
    fn ast(&self) -> &impl CteRead<Error = Self::Error>;
    /// Calls the module-local extension callback (`op >= 100`).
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
            self.ast().node_info(n, false)?[0]
        })
    }

    fn unwrap_relabel(&self, n: u64) -> Result<(u64, u64), Self::Error> {
        if n == 0 {
            return Ok((TAG_NULL, 0));
        }
        let r = self.ast().node_info(n, true)?;
        Ok((r[0], r[1]))
    }

    fn list_len(&self, l: u64) -> Result<i32, Self::Error> {
        Ok(if l == 0 { 0 } else { self.ast().len(l)? })
    }

    fn list_nth(&self, l: u64, i: i32) -> Result<u64, Self::Error> {
        self.ast().nth(l, i)
    }

    fn list_items(&self, l: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        let n = self.list_len(l)?;
        let mut out = sift_host::StackVec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            out.push(self.list_nth(l, i)?);
        }
        Ok(out)
    }

    fn list_single(&self, l: u64) -> Result<Option<u64>, Self::Error> {
        if self.list_len(l)? != 1 {
            return Ok(None);
        }
        Ok(Some(self.list_nth(l, 0)?))
    }

    fn list_pair(&self, l: u64) -> Result<Option<(u64, u64)>, Self::Error> {
        if self.list_len(l)? != 2 {
            return Ok(None);
        }
        Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
    }

    fn list_append(&self, l: u64, p: u64) -> Result<u64, Self::Error> {
        self.ast().append(l, p)
    }

    fn list_free(&self, l: u64) -> Result<(), Self::Error> {
        if l != 0 {
            self.ast().free_list(l)?;
        }
        Ok(())
    }

    fn bms_has(&self, b: u64, x: i32) -> Result<bool, Self::Error> {
        Ok(b != 0 && self.ast().bitmap_has(b, x)?)
    }

    fn bms_overlap(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(a != 0 && b != 0 && self.ast().bitmap_overlap(a, b)?)
    }

    fn bms_free(&self, b: u64) -> Result<(), Self::Error> {
        if b != 0 {
            self.ast().free_bitmap(b)?;
        }
        Ok(())
    }

    fn qinfo(&self, q: u64) -> Result<[u64; 4], Self::Error> {
        if q == 0 {
            Ok([0; 4])
        } else {
            self.ast().query_head(q)
        }
    }

    fn qinfo2(&self, q: u64) -> Result<[u64; 4], Self::Error> {
        if q == 0 {
            Ok([0; 4])
        } else {
            self.ast().query_tail(q)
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
        Ok(Some(self.ast().rte_fields(rte)?))
    }

    fn cte_inlined(&self, cte: u64) -> Result<bool, Self::Error> {
        self.ast().cte_inlined(cte)
    }

    fn fold_spine(&self, n: u64) -> Result<Option<u64>, Self::Error> {
        let r = self.ast().fold_constants(n, 0)?;
        Ok((r[0] != 0).then_some(r[1]))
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
}

impl<T: PgAstHost> PgAstExt for T {}
