use sift_plan_ir::query::records::{
    ConstHead, CteHead, FromHead, FuncHead, Handle, JoinAlias, JoinHead, NodeInfo, OpHead, QueryHead, QueryTail,
    RteHead, SetHead, TleHead, VarHead,
};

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
    type Node: Handle;
    fn node_info(&self, node: Self::Node, strip: bool) -> Result<NodeInfo<Self::Node>, Self::Error>;
    fn len(&self, list: Self::Node) -> Result<i32, Self::Error>;
    fn nth(&self, list: Self::Node, index: i32) -> Result<Self::Node, Self::Error>;
    fn append(&self, list: Self::Node, node: Self::Node) -> Result<Self::Node, Self::Error>;
    fn free_list(&self, list: Self::Node) -> Result<(), Self::Error>;
    fn bitmap_next(&self, set: Self::Node, member: i32) -> Result<i32, Self::Error>;
    fn bitmap_has(&self, set: Self::Node, member: i32) -> Result<bool, Self::Error>;
    fn bitmap_overlap(&self, a: Self::Node, b: Self::Node) -> Result<bool, Self::Error>;
    fn free_bitmap(&self, set: Self::Node) -> Result<(), Self::Error>;
    fn query_head(&self, q: Self::Node) -> Result<QueryHead<Self::Node>, Self::Error>;
    fn query_tail(&self, q: Self::Node) -> Result<QueryTail<Self::Node>, Self::Error>;
    fn rte_fields(&self, rte: Self::Node) -> Result<RteHead<Self::Node>, Self::Error>;
    fn cte_fields(&self, cte: Self::Node, rte: Self::Node) -> Result<CteHead<Self::Node>, Self::Error>;
    fn range_ref(&self, node: Self::Node) -> Result<i32, Self::Error>;
    fn from_fields(&self, from: Self::Node) -> Result<FromHead<Self::Node>, Self::Error>;
    fn join_fields(&self, join: Self::Node) -> Result<JoinHead<Self::Node>, Self::Error>;
    fn set_fields(&self, setop: Self::Node) -> Result<SetHead<Self::Node>, Self::Error>;
    fn target_fields(&self, target: Self::Node) -> Result<TleHead<Self::Node>, Self::Error>;
    fn var_fields(&self, var: Self::Node) -> Result<VarHead<Self::Node>, Self::Error>;
    fn const_fields(&self, node: Self::Node) -> Result<ConstHead, Self::Error>;
    fn operator_fields(&self, node: Self::Node) -> Result<OpHead<Self::Node>, Self::Error>;
    fn function_fields(&self, node: Self::Node) -> Result<FuncHead<Self::Node>, Self::Error>;
    fn join_alias(&self, join: Self::Node) -> Result<JoinAlias, Self::Error>;
    fn range_function(&self, function: Self::Node) -> Result<Self::Node, Self::Error>;
    fn fold_constants(&self, node: Self::Node, depth: i32) -> Result<Option<Self::Node>, Self::Error>;
    fn equal(&self, a: Self::Node, b: Self::Node) -> Result<bool, Self::Error>;
    fn ands_implicit(&self, node: Self::Node) -> Result<Self::Node, Self::Error>;
    fn pull_vars(&self, node: Self::Node) -> Result<Self::Node, Self::Error>;
    fn pull_varnos(&self, node: Self::Node) -> Result<Self::Node, Self::Error>;
    fn relids_jt(&self, node: Self::Node) -> Result<Self::Node, Self::Error>;
    fn get_tle(&self, targets: Self::Node, resno: u64) -> Result<Self::Node, Self::Error>;
    fn volatile(&self, node: Self::Node) -> Result<bool, Self::Error>;
    fn replaces(&self, node: Self::Node) -> Result<bool, Self::Error>;
    fn outer_ref(&self, node: Self::Node) -> Result<bool, Self::Error>;
    fn may_raise(&self, node: Self::Node) -> Result<bool, Self::Error>;
    fn contain_var(&self, node: Self::Node) -> Result<bool, Self::Error>;
    fn unnullable(&self, jointree: Self::Node, varno: u64) -> Result<bool, Self::Error>;
    fn qual_raise(&self, node: Self::Node, query: Self::Node) -> Result<bool, Self::Error>;
    fn expr_raise(&self, node: Self::Node, query: Self::Node) -> Result<bool, Self::Error>;
    fn sorts_raise(&self, query: Self::Node) -> Result<bool, Self::Error>;
    fn cte_raise(&self, cte: Self::Node) -> Result<bool, Self::Error>;
    fn has_sublink(&self, node: Self::Node) -> Result<bool, Self::Error>;
    fn nonstrict(&self, node: Self::Node) -> Result<bool, Self::Error>;
    fn vars_lvl(&self, node: Self::Node, level: u64) -> Result<Self::Node, Self::Error>;
    fn cte_inlined(&self, cte: Self::Node) -> Result<bool, Self::Error>;
}

pub trait PgAstHost {
    type Error;
    type Node: Handle;
    fn ast(&self) -> &impl CteRead<Error = Self::Error, Node = Self::Node>;
}

/// Convenience wrappers over [`PgAstHost`].
pub(crate) trait PgAstExt: PgAstHost {
    fn tag(&self, n: Self::Node) -> Result<u64, Self::Error> {
        Ok(if n.is_null() { TAG_NULL } else { self.ast().node_info(n, false)?.tag })
    }

    fn unwrap_relabel(&self, n: Self::Node) -> Result<(u64, Self::Node), Self::Error> {
        if n.is_null() {
            return Ok((TAG_NULL, n));
        }
        let r = self.ast().node_info(n, true)?;
        Ok((r.tag, r.node))
    }

    fn list_len(&self, l: Self::Node) -> Result<i32, Self::Error> {
        Ok(if l.is_null() { 0 } else { self.ast().len(l)? })
    }

    fn list_nth(&self, l: Self::Node, i: i32) -> Result<Self::Node, Self::Error> {
        self.ast().nth(l, i)
    }

    fn list_items(&self, l: Self::Node) -> Result<sift_host::StackVec<Self::Node, 16>, Self::Error> {
        let n = self.list_len(l)?.max(0) as usize;
        sift_host::StackVec::try_from_fn(n, |i| self.list_nth(l, i as i32))
    }

    sift_host::pg_list_default_methods!(ref_single_pair Self::Error, Self::Node);

    fn list_append(&self, l: Self::Node, p: Self::Node) -> Result<Self::Node, Self::Error> {
        self.ast().append(l, p)
    }

    fn list_free(&self, l: Self::Node) -> Result<(), Self::Error> {
        if !l.is_null() {
            self.ast().free_list(l)?;
        }
        Ok(())
    }

    fn bms_has(&self, b: Self::Node, x: i32) -> Result<bool, Self::Error> {
        Ok(!b.is_null() && self.ast().bitmap_has(b, x)?)
    }

    fn bms_overlap(&self, a: Self::Node, b: Self::Node) -> Result<bool, Self::Error> {
        Ok(!a.is_null() && !b.is_null() && self.ast().bitmap_overlap(a, b)?)
    }

    fn bms_free(&self, b: Self::Node) -> Result<(), Self::Error> {
        if !b.is_null() {
            self.ast().free_bitmap(b)?;
        }
        Ok(())
    }

    fn qinfo(&self, q: Self::Node) -> Result<QueryHead<Self::Node>, Self::Error> {
        if q.is_null() { Ok(QueryHead::default()) } else { self.ast().query_head(q) }
    }

    fn qinfo2(&self, q: Self::Node) -> Result<QueryTail<Self::Node>, Self::Error> {
        if q.is_null() { Ok(QueryTail::default()) } else { self.ast().query_tail(q) }
    }

    fn rt_fetch(&self, q: Self::Node, rti: i32) -> Result<Option<RteHead<Self::Node>>, Self::Error> {
        if q.is_null() || rti < 1 {
            return Ok(None);
        }
        let rt = self.qinfo(q)?.rtable;
        let len = self.list_len(rt)?;
        if rti > len {
            return Ok(None);
        }
        let rte = self.list_nth(rt, rti - 1)?;
        Ok(Some(self.ast().rte_fields(rte)?))
    }

    fn cte_inlined(&self, cte: Self::Node) -> Result<bool, Self::Error> {
        self.ast().cte_inlined(cte)
    }

    fn fold_spine(&self, n: Self::Node) -> Result<Option<Self::Node>, Self::Error> {
        self.ast().fold_constants(n, 0)
    }
}

impl<T: PgAstHost> PgAstExt for T {}
