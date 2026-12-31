//! PostgreSQL nodes in the memory of a test.
use core::ptr;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::nodes::PgNodeType;
use sift_pg_base::sys::pg::{List, ListCell, Node, NodeTag};

pub fn node<T: PgNodeType>(tag: NodeTag, fill: impl FnOnce(&mut T)) -> Box<T> {
    // SAFETY: PostgreSQL makes its nodes from zeroed memory, too.
    let mut node: Box<T> = unsafe { Box::new(core::mem::zeroed()) };
    fill(&mut node);
    // SAFETY: every node begins with its tag.
    unsafe { ptr::from_mut(&mut *node).cast::<NodeTag>().write(tag) };
    node
}

pub fn borrow<T: PgNodeType>(node: &T) -> PgRef<'_, Node> {
    // SAFETY: the test keeps the node and what it points to.
    unsafe { PgRef::from_raw(ptr::from_ref(node).cast()) }.unwrap()
}

pub fn cells(tag: NodeTag, cells: &mut [ListCell]) -> Box<List> {
    node(tag, |list: &mut List| (list.length, list.elements) = (cells.len() as i32, cells.as_mut_ptr()))
}

pub fn cell<T>(node: &T) -> ListCell {
    ListCell { ptr_value: ptr::from_ref(node).cast_mut().cast() }
}
