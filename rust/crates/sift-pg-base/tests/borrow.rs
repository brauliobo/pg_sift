#![cfg(feature = "host-pg")]
use core::ptr;
use sift_pg_base::{
    callback::Callback,
    pg::borrow::PgListRef,
    sys::{Node, SiftPgLayout},
};

#[repr(C)]
struct Header {
    len: i32,
    cells: *const *const i32,
}

#[unsafe(no_mangle)]
static sift_pg_layout: SiftPgLayout = SiftPgLayout {
    list_elements: core::mem::offset_of!(Header, cells),
    size_listcell: size_of::<*const i32>(),
    t_var: 99,
    // SAFETY: layout fields are integer offsets and constants.
    ..unsafe { core::mem::zeroed() }
};

#[test]
fn nullable_nodes_preserve_list_positions() {
    let tags = [11, 13];
    let cells = [
        ptr::from_ref(&tags[0]),
        ptr::null(),
        ptr::from_ref(&tags[1]),
    ];
    let header = Header {
        len: 3,
        cells: cells.as_ptr(),
    };
    // SAFETY: the test layout describes the immutable cells and node headers.
    let list = unsafe { PgListRef::<Node>::from_raw(ptr::from_ref(&header).cast()) };
    assert_eq!(list.len(), 3);
    assert_eq!(
        list.iter().map(|n| n.map(|n| n.tag())).collect::<Vec<_>>(),
        [Some(11), None, Some(13)]
    );
    assert!(list.get(usize::MAX).is_none());
    assert!(list.get(0).unwrap().var().is_none());
    // SAFETY: NIL is empty.
    assert!(unsafe { PgListRef::<Node>::from_raw(ptr::null()) }.is_empty());
}

#[test]
fn callback_reborrows_stack_state() {
    let mut value = 2;
    let mut callback = Callback::new(&mut value);
    for delta in [3, 5] {
        // SAFETY: synchronous invocation uses the matching type once.
        unsafe { Callback::<i32>::invoke(callback.as_arg(), |v| *v += delta) }
    }
    assert_eq!(value, 10);
}
