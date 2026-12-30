//! PG-version-independent AST tag and flag constants shared across safe planner IR passes.

pub const PG_NODE_QUERY: u8 = 1;
pub const PG_NODE_RANGE_TBL_REF: u8 = 2;
pub const PG_NODE_FROM_EXPR: u8 = 3;
pub const PG_NODE_JOIN_EXPR: u8 = 4;
pub const PG_NODE_SETOP: u8 = 5;
pub const PG_NODE_VAR: u8 = 6;
pub const PG_NODE_CONST: u8 = 7;
pub const PG_NODE_OPER_EXPR: u8 = 9;
pub const PG_NODE_FUNC_EXPR: u8 = 10;
pub const PG_NODE_NULL_TEST: u8 = 11;
pub const PG_NODE_SAOP: u8 = 14;
pub const PG_NODE_SUBLINK: u8 = 15;
pub const PG_NODE_RELABEL: u8 = 16;
pub const PG_NODE_AGGREF: u8 = 17;
pub const PG_NODE_COALESCE: u8 = 18;
pub const PG_NODE_TARGET_ENTRY: u8 = 19;
pub const PG_NODE_LIST: u8 = 20;

/// Compact `JoinType` values returned by `sift_pg_join_fields` / `sift_pg_rte_fields`.
pub const PG_JOIN_INNER: u8 = 0;
pub const PG_JOIN_LEFT: u8 = 1;
pub const PG_JOIN_FULL: u8 = 2;
pub const PG_JOIN_RIGHT: u8 = 3;
pub const PG_JOIN_SEMI: u8 = 4;
pub const PG_JOIN_ANTI: u8 = 5;

/// Compact `RTEKind` values returned by `sift_pg_rte_fields`.
pub const PG_RTE_RELATION: u8 = 0;
pub const PG_RTE_SUBQUERY: u8 = 1;
pub const PG_RTE_JOIN: u8 = 2;
pub const PG_RTE_FUNCTION: u8 = 3;
pub const PG_RTE_VALUES: u8 = 4;
pub const PG_RTE_CTE: u8 = 5;
pub const PG_RTE_GROUP: u8 = 6;
pub const PG_RTE_OTHER: u8 = 7;

/// Bitflags returned by `sift_pg_rte_fields`.
pub const PG_RTE_LATERAL: u32 = 1 << 0;
pub const PG_RTE_SELF_REF: u32 = 1 << 1;
pub const PG_RTE_SEC_QUALS: u32 = 1 << 2;
pub const PG_RTE_TABLESAMPLE: u32 = 1 << 3;
pub const PG_RTE_SEC_BARRIER: u32 = 1 << 4;
pub const PG_RTE_FOREIGN_TABLE: u32 = 1 << 7;

/// Bitflags returned by `sift_pg_query_flags`.
pub const PG_Q_SELECT: u32 = 1 << 0;
pub const PG_Q_HAS_AGGS: u32 = 1 << 1;
pub const PG_Q_HAS_WINDOW: u32 = 1 << 2;
pub const PG_Q_HAS_SRFS: u32 = 1 << 3;
pub const PG_Q_HAS_SUBLINKS: u32 = 1 << 4;
pub const PG_Q_HAS_DISTINCT_ON: u32 = 1 << 5;
pub const PG_Q_HAS_MOD_CTE: u32 = 1 << 6;
pub const PG_Q_HAS_ROW_SEC: u32 = 1 << 7;
pub const PG_Q_HAS_GSETS: u32 = 1 << 9;
pub const PG_Q_HAS_GROUP_CLAUSE: u32 = 1 << 10;
pub const PG_Q_HAS_DISTINCT: u32 = 1 << 11;
pub const PG_Q_HAS_SORT: u32 = 1 << 12;
pub const PG_Q_HAS_LIMIT: u32 = 1 << 13;
pub const PG_Q_HAS_ROWMARKS: u32 = 1 << 14;
pub const PG_Q_HAS_HAVING: u32 = 1 << 15;
pub const PG_Q_HAS_SETOPS: u32 = 1 << 16;
pub const PG_Q_HAS_CTES: u32 = 1 << 17;
pub const PG_Q_HAS_PERMINFOS: u32 = 1 << 18;
pub const PG_Q_HAS_OFFSET: u32 = 1 << 19;

/// Compact `CTEMaterialize` values returned by `sift_pg_cte_fields`.
pub const PG_CTE_MAT_DEFAULT: u8 = 0;
pub const PG_CTE_MAT_ALWAYS: u8 = 1;
pub const PG_CTE_MAT_NEVER: u8 = 2;

/// RT-flag bits matching `sift-abi`.
pub const RT_WHOLE: u8 = 1;
pub const RT_UNCOND: u8 = 2;
pub(crate) const RT_UNCOND_W: u8 = 4;
pub const RT_LOCAL_UNCOND_W: u8 = 8;

/// EC-safety flag bits matching `sift-abi`.
pub(crate) const EC_ALLOW_EXPR_EQ: u8 = 1;
pub(crate) const EC_LEVEL0_ONLY: u8 = 2;
pub(crate) const EC_ALLOW_IS_NULL: u8 = 4;
pub(crate) const EC_ALLOW_NON_HASH_OP: u8 = 8;

/// Copy caps and `sift-abi`.
pub(crate) const CTE_MAX_COPIES: i32 = 32;

/// Opaque non-owning handle to a PostgreSQL AST node.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
#[repr(transparent)]
pub struct PgPtr {
    pub raw: *mut sift_abi::PgNode,
}

impl PgPtr {
    #[inline]
    pub const fn new(raw: *mut sift_abi::PgNode) -> Self {
        Self { raw }
    }
    #[inline]
    pub const fn cast<T>(self) -> *mut T {
        self.raw.cast()
    }
    #[inline]
    pub const fn is_null(self) -> bool {
        self.raw.is_null()
    }

    #[inline]
    pub const fn is_none(self) -> bool {
        self.is_null()
    }

    #[inline]
    pub const fn is_some(self) -> bool {
        !self.is_null()
    }

    #[inline]
    pub const fn as_opt(self) -> Option<Self> {
        if self.is_null() { None } else { Some(self) }
    }
}

/// Snapshot of `Query` flags and child list/tree pointers.
#[derive(Copy, Clone, Debug, Default)]
pub struct PgQueryInfo {
    pub flags: u32,
    pub rtable: PgPtr,
    pub jointree: PgPtr,
    pub setops: PgPtr,
    pub tlist: PgPtr,
    pub ctes: PgPtr,
    pub gclause: PgPtr,
    pub wclause: PgPtr,
    pub having: PgPtr,
}

/// Snapshot of `RangeTblEntry` fields.
#[derive(Clone, Debug, Default)]
pub struct PgRteInfo {
    pub kind: u8,
    pub jtype: u8,
    pub flags: u32,
    pub relid: u32,
    pub ctelevelsup: u32,
    pub subquery: PgPtr,
    pub aux: PgPtr,
    pub ctename: sift_host::SmallStr,
}

/// Snapshot of `RangeTblRef` / `FromExpr` / `JoinExpr` / `SetOperationStmt` fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct PgJoinInfo {
    pub kind: u8,
    pub jtype: u8,
    pub rti: i32,
    pub a: PgPtr,
    pub b: PgPtr,
    pub quals: PgPtr,
}

/// Snapshot of `CommonTableExpr` fields.
#[derive(Clone, Debug, Default)]
pub struct PgCteInfo {
    pub mat: u8,
    pub recursive: bool,
    pub refcount: i32,
    pub ctequery: PgPtr,
    pub name: sift_host::SmallStr,
}

/// Snapshot of `Var` fields.
#[derive(Copy, Clone, Debug, Default)]
pub struct PgVarInfo {
    pub varno: u32,
    pub levelsup: u32,
    pub vartype: u32,
    pub varcollid: u32,
    pub varattno: i16,
}

impl PgVarInfo {
    /// True for a current-level user attribute (`levelsup == 0 && varattno > 0`).
    #[inline]
    pub(crate) const fn is_local_user(self) -> bool {
        self.levelsup == 0 && self.varattno > 0
    }
}

/// Shared read/primitive host trait over PostgreSQL AST nodes.
pub trait PgAstRead {
    type Error;

    fn check_stack_and_int(&mut self) -> Result<(), Self::Error>;
    fn node_kind(&self, n: PgPtr) -> u8;
    fn list_len(&self, list: PgPtr) -> usize;
    fn list_nth(&self, list: PgPtr, idx: usize) -> PgPtr;
    fn list_nth_int(&self, list: PgPtr, idx: usize) -> i32;
    fn list_nth_oid(&self, list: PgPtr, idx: usize) -> u32;

    #[inline]
    fn list_items(&self, list: PgPtr) -> sift_host::StackVec<PgPtr, 16> {
        (0..self.list_len(list))
            .map(|i| self.list_nth(list, i))
            .collect()
    }

    #[inline]
    fn list_ints(&self, list: PgPtr) -> sift_host::StackVec<i32, 16> {
        (0..self.list_len(list))
            .map(|i| self.list_nth_int(list, i))
            .collect()
    }

    #[inline]
    fn list_oids(&self, list: PgPtr) -> sift_host::StackVec<u32, 16> {
        (0..self.list_len(list))
            .map(|i| self.list_nth_oid(list, i))
            .collect()
    }

    #[inline]
    fn list_pair(&self, list: PgPtr) -> Option<(PgPtr, PgPtr)> {
        (self.list_len(list) == 2).then(|| (self.list_nth(list, 0), self.list_nth(list, 1)))
    }
    fn bms_member(&self, bms: PgPtr, x: i32) -> bool;
    fn bms_empty(&self, bms: PgPtr) -> bool;
    fn bms_members(&self, bms: PgPtr) -> Vec<u32>;
    fn query_info(&self, q: PgPtr) -> PgQueryInfo;
    fn rte_info(&self, rte: PgPtr) -> PgRteInfo;
    fn join_info(&self, n: PgPtr) -> PgJoinInfo;
    fn cte_info(&self, cte: PgPtr) -> PgCteInfo;
    fn var_info(&self, var: PgPtr) -> PgVarInfo;
    fn sgc_ref(&self, sgc: PgPtr) -> u32;
    fn wc_partition(&self, wc: PgPtr) -> PgPtr;
    fn equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Error>;
    fn contain_volatile(&mut self, n: PgPtr) -> Result<bool, Self::Error>;
    fn list_append(&mut self, list: PgPtr, elem: PgPtr) -> Result<PgPtr, Self::Error>;
    fn list_append_unique_ptr(&mut self, list: PgPtr, elem: PgPtr) -> Result<PgPtr, Self::Error>;
    fn bms_add(&mut self, bms: PgPtr, x: i32) -> Result<PgPtr, Self::Error>;
    fn collect_sublink_queries(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Error>;
}

/// Returns true when any node in `seen` equals `target` via `PgAstRead::equal`.
pub(crate) fn contains_equal<H: PgAstRead + ?Sized>(
    h: &mut H,
    seen: &[PgPtr],
    target: PgPtr,
) -> Result<bool, H::Error> {
    for &prev in seen {
        if h.equal(target, prev)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Copies all pointer elements of a PG `List` into a stack-backed `StackVec<PgPtr, 16>`.
#[inline]
pub fn list_ptrs<H: PgAstRead + ?Sized>(h: &H, list: PgPtr) -> sift_host::StackVec<PgPtr, 16> {
    let n = h.list_len(list);
    let mut out = sift_host::StackVec::with_capacity(n);
    for i in 0..n {
        out.push(h.list_nth(list, i));
    }
    out
}

/// Fetches 1-based `rti` from `q->rtable` when in range.
pub(crate) fn rte_at<H: PgAstRead + ?Sized>(h: &H, q: PgPtr, rti: u32) -> Option<PgPtr> {
    if q.is_none() || rti == 0 {
        return None;
    }
    let rt = h.query_info(q).rtable;
    let idx = (rti - 1) as usize;
    (idx < h.list_len(rt)).then(|| h.list_nth(rt, idx))
}

/// Finds a named `CommonTableExpr` in `owner->cteList`.
pub(crate) fn find_cte_by_name<H: PgAstRead + ?Sized>(
    h: &H,
    owner: PgPtr,
    name: &str,
) -> Option<(PgPtr, PgCteInfo)> {
    let ctes = h.query_info(owner).ctes;
    for i in 0..h.list_len(ctes) {
        let cte = h.list_nth(ctes, i);
        let info = h.cte_info(cte);
        if info.name == name {
            return Some((cte, info));
        }
    }
    None
}

/// Collects direct `RTE_SUBQUERY` child `Query` nodes of `q`, then those of `cteList` when asked.
fn sub_queries<H: PgAstRead + ?Sized>(h: &H, q: PgPtr, include_ctes: bool) -> Vec<PgPtr> {
    let qi = h.query_info(q);
    let mut out = Vec::new();
    for rte in list_ptrs(h, qi.rtable) {
        let ri = h.rte_info(rte);
        if ri.kind == PG_RTE_SUBQUERY && ri.subquery.is_some() {
            out.push(ri.subquery);
        }
    }
    if include_ctes {
        for cte in list_ptrs(h, qi.ctes) {
            let cq = h.cte_info(cte).ctequery;
            if h.node_kind(cq) == PG_NODE_QUERY {
                out.push(cq);
            }
        }
    }
    out
}

/// Collects direct `RTE_SUBQUERY` and `cteList` child `Query` nodes of `q`.
pub(crate) fn direct_sub_and_cte_queries<H: PgAstRead + ?Sized>(h: &H, q: PgPtr) -> Vec<PgPtr> {
    sub_queries(h, q, true)
}

/// Collects direct child `Query` nodes of `q` from `rtable`, optionally `cteList`, and `SubLink`s.
pub(crate) fn collect_child_queries<H: PgAstRead + ?Sized>(
    h: &mut H,
    q: PgPtr,
    include_ctes: bool,
) -> Result<Vec<PgPtr>, H::Error> {
    let mut out = sub_queries(h, q, include_ctes);
    out.extend(h.collect_sublink_queries(q)?);
    Ok(out)
}
