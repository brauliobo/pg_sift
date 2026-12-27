#![forbid(unsafe_code)]

use sift_f2_wire::tail_pass::admit::{Admission, List, Window, admit};

const NONE: u32 = u32::MAX;

fn list(parts: u32) -> List {
    List {
        parts,
        listed: parts as i32,
        highest: 900,
        tail: NONE,
        page_parts: 64,
        ..List::default()
    }
}

fn window(offset: i32) -> Window {
    Window {
        holders: 32,
        pages: 1,
        cut: 800,
        offset,
        limit: 32,
        streamed: false,
    }
}

#[test]
fn a_list_is_sliced_to_the_reads_left_and_resumed() {
    let (mut left, l) = (3 + 2 * 4, list(5));
    let first = admit(&l, &window(0), &mut left);
    assert_eq!(
        (first.admitted, first.take, first.skip, first.offset),
        (true, 2, 0, 2)
    );
    assert_eq!(left, 0);

    let mut left = 100;
    let rest = admit(&l, &window(first.offset), &mut left);
    assert_eq!((rest.take, rest.skip, rest.offset), (3, 2, 0));
}

#[test]
fn an_empty_window_still_takes_one_part_and_a_later_one_refuses() {
    let l = list(5);
    let mut left = 3;
    let first = admit(&l, &window(0), &mut left);
    assert_eq!((first.take, left), (1, 0));

    let mut left = 3;
    let later = Window {
        holders: 8,
        ..window(0)
    };
    assert!(!admit(&l, &later, &mut left).admitted);
}

#[test]
fn a_packed_swap_leaves_the_list_as_read() {
    let l = List {
        head_packed: true,
        head_block: 850,
        ..list(1)
    };
    assert!(l.packed_swap(800));
    let mut left = 3;
    let got = admit(&l, &window(0), &mut left);
    assert_eq!(
        got,
        Admission {
            admitted: true,
            ..Admission::default()
        }
    );
    assert_eq!(left, 0);
}

#[test]
fn a_long_pinned_list_is_checkpointed_first() {
    assert!(list(65).needs_checkpoint(3, 800));
    assert!(!list(65).needs_checkpoint(2, 800));
    assert!(!list(65).needs_checkpoint(3, 901));
}
