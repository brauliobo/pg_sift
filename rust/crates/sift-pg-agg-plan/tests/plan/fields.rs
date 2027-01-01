#![cfg(test)]

use super::*;
use sift_pg_sys::pg::{NodeTag, RangeTblRef};

fn update(node: *mut sift_abi::PgNode) -> Result<(), sift_host::SiftError> {
    set_fields!(node, RangeTblRef, rtindex = 8);
    Ok(())
}

#[test]
fn checked_owner_for_reads_and_writes() {
    let mut entry = RangeTblRef { type_: NodeTag::T_RangeTblRef, rtindex: 3 };
    let ptr = core::ptr::from_mut(&mut entry).cast();
    let node = unsafe { PgRef::from_raw(ptr) };
    assert_eq!(typed::<RangeTblRef>(node).map(|r| r.rtindex()), Some(3));
    assert!(typed::<sift_pg_sys::pg::Query>(node).is_none());
    assert_eq!(field!(node, RangeTblRef, rtindex), 3);
    assert_eq!(field!(&ptr, RangeTblRef, rtindex), 3);
    assert_eq!(field!(None, RangeTblRef, rtindex), 0);
    assert!(child!(node, Query, jointree).is_none());
    assert!(child!(&ptr, Query, rtable).is_none());
    assert!(child!(node, Var, varnullingrels).is_none());
    assert!(required::<sift_pg_sys::pg::Query>(node).is_err());
    assert!(update(ptr).is_ok());
    assert_eq!(entry.rtindex, 8);
    let mut entry = RangeTblRef { type_: NodeTag::T_Var, rtindex: 4 };
    let ptr = core::ptr::from_mut(&mut entry).cast();
    assert!(update(ptr).is_err());
    assert_eq!(entry.rtindex, 4);
    assert!(update(core::ptr::null_mut()).is_err());
}
