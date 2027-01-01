//! The readers of a host's query tree that the planner proofs and rewrites share.

use super::records::{
    ConstHead, CteHead, FromHead, FuncHead, Handle, JoinAlias, JoinHead, NodeInfo, OpHead, QueryHead, QueryTail,
    RteHead, SetHead, TleHead, VarHead,
};
/// The nodes of an expression.
pub trait ExprReader {
    type Error;
    type Node: Handle;
    fn node_info(&self, node: Self::Node, strip: bool) -> Result<NodeInfo<Self::Node>, Self::Error>;
    fn len(&self, list: Self::Node) -> Result<i32, Self::Error>;
    fn nth(&self, list: Self::Node, index: i32) -> Result<Self::Node, Self::Error>;
    fn target_fields(&self, target: Self::Node) -> Result<TleHead<Self::Node>, Self::Error>;
    fn var_fields(&self, var: Self::Node) -> Result<VarHead<Self::Node>, Self::Error>;
    fn const_fields(&self, node: Self::Node) -> Result<ConstHead, Self::Error>;
    fn operator_fields(&self, node: Self::Node) -> Result<OpHead<Self::Node>, Self::Error>;
    fn function_fields(&self, node: Self::Node) -> Result<FuncHead<Self::Node>, Self::Error>;

    /// The items of a list, which may be absent.
    fn items(&self, list: Self::Node) -> Result<Vec<Self::Node>, Self::Error> {
        let n = if list.is_null() { 0 } else { self.len(list)? };
        (0..n).map(|i| self.nth(list, i)).collect()
    }
}

/// The nodes of a query around its expressions, with the proofs about them.
pub trait NodeReader: ExprReader {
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
