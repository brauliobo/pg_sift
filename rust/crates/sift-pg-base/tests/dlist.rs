#![cfg(feature = "host-pg")]

#[path = "common/no_server.rs"]
mod no_server;

use sift_pg_base::pg::dlist;
use sift_pg_sys::pg::{dlist_head, dlist_node};

struct Lists {
    head: dlist_head,
    nodes: [dlist_node; 4],
}

impl Lists {
    fn new() -> Box<Self> {
        Box::new(Self { head: dlist::EMPTY, nodes: [dlist::UNLINKED; 4] })
    }
}

/// The positions in `nodes` of the nodes in the list, in its order.
unsafe fn order(lists: *mut Lists) -> Vec<usize> {
    let mut seen = Vec::new();
    // SAFETY: the caller passes live lists, and every linked node is one of `nodes`.
    unsafe {
        let base = (&raw const (*lists).nodes).cast::<dlist_node>();
        dlist::for_each(&raw const (*lists).head, |node| seen.push(node.cast_const().offset_from(base) as usize));
    }
    seen
}

unsafe fn node(lists: *mut Lists, at: usize) -> *mut dlist_node {
    // SAFETY: the caller passes live lists and a position in `nodes`.
    unsafe { (&raw mut (*lists).nodes).cast::<dlist_node>().add(at) }
}

#[test]
fn a_head_of_zeros_is_an_empty_list() {
    let mut lists = Lists::new();
    let lists = &raw mut *lists;
    // SAFETY: `lists` lives to the end of the test.
    unsafe {
        assert!(dlist::first(&raw const (*lists).head).is_null());
        assert_eq!(order(lists), []);
    }
}

#[test]
fn nodes_keep_their_order_at_both_ends_and_after_an_unlink() {
    let mut lists = Lists::new();
    let lists = &raw mut *lists;
    // SAFETY: as above; each node is linked once and unlinked while it is in the list.
    unsafe {
        let head = &raw mut (*lists).head;
        dlist::push_last(head, node(lists, 1));
        dlist::push_last(head, node(lists, 2));
        dlist::push_first(head, node(lists, 0));
        dlist::push_last(head, node(lists, 3));
        assert_eq!(order(lists), [0, 1, 2, 3]);
        dlist::unlink(node(lists, 1));
        assert_eq!(order(lists), [0, 2, 3]);
        dlist::unlink(node(lists, 0));
        assert_eq!(dlist::first(head), node(lists, 2));
        dlist::push_last(head, node(lists, 0));
        assert_eq!(order(lists), [2, 3, 0]);
    }
}

#[test]
fn a_visit_may_unlink_the_node_it_gets() {
    let mut lists = Lists::new();
    let lists = &raw mut *lists;
    // SAFETY: as above; the visit changes only its own node.
    unsafe {
        let head = &raw mut (*lists).head;
        for at in 0..4 {
            dlist::push_last(head, node(lists, at));
        }
        let mut visits = 0;
        dlist::for_each(head, |node| {
            dlist::unlink(node);
            *node = dlist::UNLINKED;
            visits += 1;
        });
        assert_eq!(visits, 4);
        assert!(dlist::first(head).is_null());
        dlist::push_first(head, node(lists, 2));
        assert_eq!(order(lists), [2]);
    }
}
