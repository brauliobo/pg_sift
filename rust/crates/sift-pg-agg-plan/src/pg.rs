pub use sift_pg_base::pg::*;
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_special_vars() -> (u32, u32, u32) {
    crate::plan::s1::host::s1_special_vars().unwrap_or(((-1i32) as u32, (-2i32) as u32, (-3i32) as u32))
}
#[inline]
pub fn p2u<T>(p: *const T) -> u64 {
    p.expose_provenance() as u64
}
#[inline]
pub fn u64_ptr<T>(word: u64) -> *mut T {
    core::ptr::with_exposed_provenance_mut(word as usize)
}
#[inline]
pub fn u64_const<T>(word: u64) -> *const T {
    core::ptr::with_exposed_provenance(word as usize)
}
#[inline]
pub fn node_ptr(word: u64) -> *mut sift_abi::PgNode {
    u64_ptr(word)
}

/// A second planner state of `root`'s query, whose output `create_plan` labels by `labels` when given. Adding a relation
/// moves the planner arrays and appends to the range table, so it owns all of them: two states that share them free
/// each other's.
#[cfg(feature = "host-pg")]
pub(crate) fn second_root(
    root: borrow::PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    labels: Option<borrow::PgRef<'_, sift_pg_sys::pg::PathTarget>>,
) -> Result<*mut sift_pg_sys::pg::PlannerInfo, sift_host::SiftError> {
    use sift_pg_base::guard::opt_slice;
    // SAFETY: the structs are plain C data, the copies keep the pointers of live ones, and each planner array is null
    // or has `simple_rel_array_size` entries.
    unsafe {
        let (mut copy, mut query) = (*root.as_ptr(), *(*root.as_ptr()).parse);
        query.rtable = pg_try_call(|| sift_pg_sys::pg::list_copy(query.rtable))?;
        if let Some(target) = labels {
            copy.processed_tlist = pg_try_call(|| sift_pg_sys::pg::make_tlist_from_pathtarget(target.as_ptr()))?;
        }
        let len = copy.simple_rel_array_size as usize;
        copy.parse = mem::alloc_slice_current(&[query])?;
        copy.simple_rel_array = own_array(opt_slice(copy.simple_rel_array, len))?;
        copy.simple_rte_array = own_array(opt_slice(copy.simple_rte_array, len))?;
        copy.append_rel_array = own_array(opt_slice(copy.append_rel_array, len))?;
        mem::alloc_slice_current(&[copy])
    }
}
/// Null for a null array, which is the slice without entries.
#[cfg(feature = "host-pg")]
fn own_array<T: Copy>(entries: &[T]) -> Result<*mut T, sift_host::SiftError> {
    if entries.is_empty() { Ok(core::ptr::null_mut()) } else { mem::alloc_slice_current(entries) }
}

#[cfg(feature = "host-pg")]
pub(crate) type NodeOpt<'a> = Option<borrow::PgRef<'a, sift_abi::PgNode>>;
#[cfg(feature = "host-pg")]
pub(crate) fn node_raw(n: NodeOpt<'_>) -> *mut sift_abi::PgNode {
    match n {
        Some(n) => n.as_ptr(),
        None => core::ptr::null_mut(),
    }
}
#[cfg(feature = "host-pg")]
pub(crate) type PlanRootOpt<'a> = Option<borrow::PgRef<'a, sift_abi::HostPlannerInfo>>;
#[cfg(feature = "host-pg")]
pub(crate) type PlanRelOpt<'a> = Option<borrow::PgRef<'a, sift_abi::HostRelOptInfo>>;
#[cfg(feature = "host-pg")]
pub(crate) type PlanIndexOpt<'a> = Option<borrow::PgRef<'a, sift_abi::HostIndexOptInfo>>;

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn opt_abi<'a, T>(r: Option<borrow::PgRef<'a, T>>) -> NodeOpt<'a> {
    // SAFETY: `r` is null or a live PostgreSQL/planner object; `PgNode` is an opaque node handle.
    r.and_then(|r| unsafe { borrow::PgRef::from_raw(r.as_ptr().cast()) })
}

/// The same node seen as a PostgreSQL `Node`, whose tag allows typed casts.
#[cfg(feature = "host-pg")]
pub(crate) fn tagged(r: NodeOpt<'_>) -> Option<borrow::PgRef<'_, sift_pg_sys::pg::Node>> {
    // SAFETY: a `PgNode` handle is a live PostgreSQL node.
    r.and_then(|r| unsafe { borrow::PgRef::from_raw(r.as_ptr().cast()) })
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn borrow_node<'pg, T>(ptr: *mut T) -> NodeOpt<'pg> {
    unsafe { borrow::PgRef::from_raw(ptr.cast()) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn planner_node<T: nodes::PgNodeType>(node: &*mut sift_abi::PgNode) -> Option<borrow::PgRef<'_, T>> {
    tagged(unsafe { borrow::PgRef::from_raw(*node) }).and_then(borrow::PgRef::cast)
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn required_node<T: nodes::PgNodeType>(
    node: &*mut sift_abi::PgNode,
) -> Result<borrow::PgRef<'_, T>, sift_host::SiftError> {
    planner_node(node).ok_or_else(|| sift_host::SiftError::invariant("unexpected planner node type"))
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn planner_operator(node: &*mut sift_abi::PgNode) -> Option<borrow::PgRef<'_, sift_pg_sys::pg::OpExpr>> {
    planner_node::<sift_pg_sys::pg::Node>(node)?.operator().map(|(_, op)| op)
}

#[cfg(feature = "host-pg")]
pub(crate) fn planner_list(node: &*mut sift_abi::PgNode) -> borrow::PgListRef<'_, sift_pg_sys::Node> {
    planner_node::<sift_pg_sys::Node>(node).and_then(borrow::PgRef::list).unwrap_or(borrow::PgListRef::NIL)
}

#[cfg(feature = "host-pg")]
pub(crate) fn planner_ints(node: &*mut sift_abi::PgNode) -> borrow::PgIntList<'_> {
    planner_node::<sift_pg_sys::Node>(node).and_then(borrow::PgRef::cells).unwrap_or_default()
}

#[cfg(feature = "host-pg")]
pub(crate) fn planner_oids(node: &*mut sift_abi::PgNode) -> borrow::PgOidList<'_> {
    planner_node::<sift_pg_sys::Node>(node).and_then(borrow::PgRef::cells).unwrap_or_default()
}

#[cfg(feature = "host-pg")]
pub fn list_len(list: Option<borrow::PgRef<'_, sift_pg_sys::Node>>) -> i32 {
    list.map_or(0, |node| crate::plan::host::client::list_length(node.as_ptr().cast()) as i32)
}

#[cfg(feature = "host-pg")]
pub fn list_nth(
    list: borrow::PgListRef<'_, sift_pg_sys::Node>,
    index: i32,
) -> Option<borrow::PgRef<'_, sift_pg_sys::Node>> {
    list.get(index as usize)
}

#[cfg(feature = "host-pg")]
pub fn list_first(list: borrow::PgListRef<'_, sift_pg_sys::Node>) -> Option<borrow::PgRef<'_, sift_pg_sys::Node>> {
    list.get(0)
}

#[cfg(feature = "host-pg")]
pub fn list_nth_int(list: borrow::PgIntList<'_>, index: i32) -> i32 {
    list.get(index as usize).unwrap_or_default()
}
