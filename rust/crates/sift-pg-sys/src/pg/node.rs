use super::{List, ListCell, Node, NodeTag};
use core::ffi::{c_int, c_void};

pub use super::copyObjectImpl as copyObject;

/// # Safety
/// `list` must be NIL or live.
#[inline(always)]
pub unsafe fn list_length(list: *const List) -> c_int {
    // SAFETY: a list that is not NIL is live.
    if list.is_null() { 0 } else { unsafe { (*list).length } }
}

/// # Safety
/// `index` must be below the length of the live list.
#[inline(always)]
pub unsafe fn list_nth_cell(list: *const List, index: usize) -> *mut ListCell {
    // SAFETY: the caller passes an index inside the list.
    unsafe { (*list).elements.add(index) }
}

/// # Safety
/// `node` must address a live node.
#[inline(always)]
pub unsafe fn nodeTag(node: *const c_void) -> NodeTag {
    // SAFETY: every node starts with its tag.
    unsafe { (*node.cast::<Node>()).type_ }
}

/// # Safety
/// `T` must be the node struct of `tag`. Can raise an error.
#[doc(hidden)]
#[inline]
pub unsafe fn newNode<T>(tag: NodeTag) -> *mut T {
    // SAFETY: a zeroed allocation of the node's size is a valid node once it has its tag.
    unsafe {
        let node = super::palloc0(size_of::<T>() as super::Size).cast::<Node>();
        (*node).type_ = tag;
        node.cast()
    }
}

#[macro_export]
macro_rules! makeNode {
    ($node:ident) => {
        $crate::pg::newNode::<$crate::pg::$node>($crate::makeNode!(@tag $node))
    };
    (@tag $node:ident) => {
        <$crate::pg::$node as $crate::pg::TaggedNode>::TAG
    };
}

/// # Safety
/// `TAG` must be the tag of this node struct.
pub unsafe trait TaggedNode {
    const TAG: NodeTag;
}

of_live! {
    lfirst<T>(cell: *const ListCell) -> *mut T => (*cell).ptr_value.cast();
    lfirst_int(cell: *const ListCell) -> c_int => (*cell).int_value;
}

/// The cells of a list. Like foreach, it sees cells appended while it runs.
pub struct ListCells {
    list: *const List,
    next: usize,
}

impl Iterator for ListCells {
    type Item = *mut ListCell;

    #[inline(always)]
    fn next(&mut self) -> Option<*mut ListCell> {
        // SAFETY: the caller of foreach_cell keeps the list for as long as the iterator.
        unsafe {
            if self.next >= list_length(self.list) as usize {
                return None;
            }
            self.next += 1;
            Some(list_nth_cell(self.list, self.next - 1))
        }
    }
}

/// # Safety
/// `list` must be NIL or stay live, with no cell deleted, for as long as the iterator.
#[inline(always)]
unsafe fn foreach_cell(list: *const List) -> ListCells {
    ListCells { list, next: 0 }
}

/// # Safety
/// See [`foreach_cell`]; the list must hold OIDs.
#[inline(always)]
pub unsafe fn foreach_oid(list: *const List) -> impl Iterator<Item = super::Oid> {
    // SAFETY: the caller keeps the list of OIDs for as long as the iterator.
    unsafe { foreach_cell(list).map(|cell| (*cell).oid_value) }
}

/// # Safety
/// See [`foreach_cell`]; the list must hold pointers.
#[inline(always)]
pub unsafe fn foreach<T>(list: *const List) -> impl Iterator<Item = *mut T> {
    // SAFETY: the caller keeps the pointer list for as long as the iterator.
    unsafe { foreach_cell(list).map(|cell| lfirst(cell)) }
}

/// # Safety
/// `node` must be null or address a live node.
#[inline(always)]
pub unsafe fn IsA<T: TaggedNode>(node: *const c_void) -> bool {
    // SAFETY: a node that is not null is live.
    !node.is_null() && unsafe { nodeTag(node) } == T::TAG
}
