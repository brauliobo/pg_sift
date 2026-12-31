use std::rc::Rc;

use sift_alloc::Budget;
use sift_f2_l0::rows::{Cell, CellRow, Kind, Layout, Limits, RowHead, Rows, Value};
use sift_table_f2::col_delta::group_payload::fold_group;

const KINDS: [Kind; 4] = [Kind::Int, Kind::Int, Kind::Float, Kind::Text];

/// Rows with `counts` elements each in the group of column 0, all of them null.
fn rows_with(counts: &[usize]) -> Rows {
    let layout = Layout::new(KINDS.to_vec(), vec![None, Some(0), Some(0), Some(0)], Vec::new());
    let mut rows = Rows::new(Rc::new(layout), Limits::default(), Budget::new(1 << 20)).unwrap();
    for &count in counts {
        let mut cells = [Cell::NULL; 4];
        cells[0] = Cell::new(Value::Int(count as i64));
        let elems = [(); 4].map(|()| vec![Cell::NULL; count]);
        rows.push(
            RowHead::default(),
            rows.layout().key_of(|_| None, None).unwrap(),
            &CellRow { cells: &cells, elems: &elems },
        )
        .unwrap();
    }
    rows
}

fn leaf(col: u16, kind: Kind, is_elem: bool, cells: &[Cell<'_>]) -> Vec<u8> {
    let mut out = col.to_le_bytes().to_vec();
    out.extend([[1, 3, 2][kind as usize], u8::from(is_elem)]);
    out.extend((cells.len() as u32).to_le_bytes());
    for cell in cells {
        let null = u8::from(cell.value.is_none());
        out.push(null | u8::from(!cell.payload.is_empty()) << 1 | u8::from(cell.tag != 0) << 2);
        out.extend((cell.tag != 0).then_some(cell.tag));
        if !cell.payload.is_empty() {
            out.extend((cell.payload.len() as u32).to_le_bytes());
            out.extend(cell.payload);
            continue;
        }
        match cell.value {
            Some(Value::Int(value)) => out.extend(value.to_le_bytes()),
            Some(Value::Float(value)) => out.extend(value.to_le_bytes()),
            Some(Value::Text(text)) => {
                out.extend((text.len() as u32).to_le_bytes());
                out.extend(text);
            }
            None => {}
        }
    }
    out
}

fn payload(leaves: &[Vec<u8>]) -> Vec<u8> {
    [&(leaves.len() as u16).to_le_bytes()[..], &leaves.concat()].concat()
}

fn cells(rows: &Rows, col: usize) -> Vec<Cell<'_>> {
    (0..rows.column(col).len()).map(|at| rows.cell(col, at)).collect()
}

#[test]
fn a_patch_replaces_the_elements_of_its_row_alone() {
    let mut rows = rows_with(&[1, 0, 2]);
    let numbers = [7, 8, 9].map(|value| Cell::new(Value::Int(value)));
    let texts = [Cell::new(Value::Text(b"a")), Cell { tag: 5, ..Cell::NULL }, Cell::new(Value::Text(b""))];
    let count = Cell::new(Value::Int(3));
    let patch = payload(&[
        leaf(0, Kind::Int, false, &[count]),
        leaf(1, Kind::Int, true, &numbers),
        leaf(3, Kind::Text, true, &texts),
    ]);
    fold_group(&mut rows, 1, &patch, |_| true).unwrap();
    assert_eq!(rows.starts(0), [0, 1, 4, 6]);
    assert_eq!(rows.cell(0, 1), count);
    assert_eq!(cells(&rows, 1), [&[Cell::NULL][..], &numbers, &[Cell::NULL; 2]].concat());
    assert_eq!(cells(&rows, 2), [Cell::NULL; 6]);
    assert_eq!(cells(&rows, 3), [&[Cell::NULL][..], &texts, &[Cell::NULL; 2]].concat());

    fold_group(&mut rows, 1, &payload(&[leaf(1, Kind::Int, true, &[]), leaf(3, Kind::Text, true, &[])]), |_| true)
        .unwrap();
    assert_eq!(rows.starts(0), [0, 1, 1, 3]);
    assert_eq!(cells(&rows, 3), [Cell::NULL; 3]);
}

#[test]
fn a_payload_stands_in_place_of_the_value() {
    let mut rows = rows_with(&[1]);
    let stored = Cell { value: Some(Value::Int(0)), tag: 9, payload: b"[1,2]" };
    fold_group(&mut rows, 0, &payload(&[leaf(1, Kind::Int, true, &[stored])]), |_| true).unwrap();
    assert_eq!(rows.cell(1, 0), stored);
}

#[test]
fn columns_that_nobody_wants_stay_as_they_are() {
    let mut rows = rows_with(&[1]);
    let number = Cell::new(Value::Int(4));
    let patch = payload(&[leaf(0, Kind::Int, false, &[number]), leaf(1, Kind::Int, true, &[number; 2])]);
    fold_group(&mut rows, 0, &patch, |col| col == 0).unwrap();
    assert_eq!((rows.cell(0, 0), rows.starts(0)), (number, &[0, 1][..]));
    fold_group(&mut rows, 0, &payload(&[leaf(40, Kind::Int, true, &[number])]), |_| true).unwrap();
    assert_eq!(rows.starts(0), [0, 1]);
}

#[test]
fn damaged_patches_are_refused() {
    let number = Cell::new(Value::Int(4));
    let whole = payload(&[leaf(0, Kind::Int, false, &[number]), leaf(1, Kind::Int, true, &[number; 2])]);
    for len in 0..whole.len() {
        assert!(fold_group(&mut rows_with(&[1]), 0, &whole[..len], |_| true).is_err(), "{len}");
    }
    let lengths = payload(&[leaf(1, Kind::Int, true, &[number; 2]), leaf(2, Kind::Float, true, &[Cell::NULL])]);
    let kinds = payload(&[leaf(2, Kind::Int, true, &[number])]);
    let mut huge = payload(&[leaf(1, Kind::Int, true, &[])]);
    huge.truncate(6);
    huge.extend(u32::MAX.to_le_bytes());
    for patch in [lengths, kinds, huge] {
        assert!(fold_group(&mut rows_with(&[1]), 0, &patch, |_| true).is_err());
    }
}
