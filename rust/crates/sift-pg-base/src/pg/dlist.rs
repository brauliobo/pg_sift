//! PostgreSQL's intrusive list (`lib/ilist.h`). A head of zeros is an empty list.
use core::ptr;
use sift_pg_sys::pg::{dlist_head, dlist_node};

pub const UNLINKED: dlist_node = dlist_node { prev: ptr::null_mut(), next: ptr::null_mut() };
pub const EMPTY: dlist_head = dlist_head { head: UNLINKED };

/// The first node, or null when the list is empty.
///
/// # Safety
/// `list` is a live list that does not move while it has nodes.
#[inline]
pub unsafe fn first(list: *const dlist_head) -> *mut dlist_node {
    // SAFETY: the caller upholds the contract.
    unsafe {
        let end = &raw const (*list).head;
        let node = (*end).next;
        if ptr::eq(node, end) { ptr::null_mut() } else { node }
    }
}

/// Links `node` between the neighbours `prev` and `next` of `list`.
unsafe fn link(prev: *mut dlist_node, node: *mut dlist_node, next: *mut dlist_node) {
    // SAFETY: the callers pass a live node and two neighbours of a live list.
    unsafe {
        *node = dlist_node { prev, next };
        (*prev).next = node;
        (*next).prev = node;
    }
}

/// The end of the list, which is linked to itself first when the head is still zeros.
unsafe fn end(list: *mut dlist_head) -> *mut dlist_node {
    // SAFETY: the callers pass a live list.
    unsafe {
        let end = &raw mut (*list).head;
        if (*end).next.is_null() {
            *end = dlist_node { prev: end, next: end };
        }
        end
    }
}

/// # Safety
/// As [`first`]; `node` is live, in no list, and stays in place until it is unlinked.
#[inline]
pub unsafe fn push_first(list: *mut dlist_head, node: *mut dlist_node) {
    // SAFETY: the caller upholds the contract.
    unsafe {
        let end = end(list);
        link(end, node, (*end).next);
    }
}

/// # Safety
/// As [`push_first`].
#[inline]
pub unsafe fn push_last(list: *mut dlist_head, node: *mut dlist_node) {
    // SAFETY: the caller upholds the contract.
    unsafe {
        let end = end(list);
        link((*end).prev, node, end);
    }
}

/// # Safety
/// `node` is in a live list.
#[inline]
pub unsafe fn unlink(node: *mut dlist_node) {
    // SAFETY: the caller upholds the contract.
    unsafe {
        let dlist_node { prev, next } = *node;
        (*prev).next = next;
        (*next).prev = prev;
    }
}

/// Calls `visit` with every node, which may unlink or free the node it gets.
///
/// # Safety
/// As [`first`]; `visit` changes no other node of the list.
pub unsafe fn for_each(list: *const dlist_head, mut visit: impl FnMut(*mut dlist_node)) {
    // SAFETY: the caller upholds the contract; the next node is read before the visit.
    unsafe {
        let end = &raw const (*list).head;
        let mut node = first(list);
        while !node.is_null() && !ptr::eq(node, end) {
            let next = (*node).next;
            visit(node);
            node = next;
        }
    }
}
