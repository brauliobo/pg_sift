use std::rc::Rc;

use sift_alloc::Budget;
use sift_f2_l0::rows::{
    Cell, CellRow, ClusterGate, ClusterHost, ClusterPolicy, Clustered, Kind, Layout, Limits, RowHead, Rows, SortKey,
    Value,
};
use sift_host::SiftError;

/// Counts 8 bytes for each value unlike the one before.
struct RunLengths;

impl ClusterHost for RunLengths {
    fn hash_text(&self, text: &[u8]) -> u32 {
        text.iter().fold(7, |hash, &byte| hash * 31 + u32::from(byte))
    }
    fn hash_number(&self, low: u32, high: u64) -> u64 {
        (u64::from(low) ^ high).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }
    fn encoded_bytes(&self, rows: &Rows, cols: &[usize], picks: &[usize]) -> Result<u64, SiftError> {
        let runs = |&col: &usize| picks.chunk_by(|&a, &b| rows.cell(col, a) == rows.cell(col, b)).count();
        Ok(8 * cols.iter().map(runs).sum::<usize>() as u64)
    }
}

const POLICY: ClusterPolicy<'_> =
    ClusterPolicy { granule_rows: 512, time_col: None, random: &[], coded: &[], prune: false };

/// Rows of integers, sorted by their first `nsort` columns.
fn rows_of<const N: usize>(nsort: usize, len: usize, row: impl Fn(i64) -> [i64; N]) -> Rows {
    let sort = (0..nsort).map(|col| SortKey { col, flags: 0 }).collect();
    let layout = Rc::new(Layout::new(vec![Kind::Int; N], Vec::new(), sort));
    let mut rows = Rows::new(layout, Limits::default(), Budget::new(1 << 30)).unwrap();
    for at in 0..len {
        let cells = row(at as i64).map(|value| Cell::new(Value::Int(value)));
        let tid = at as u64 + 1;
        let key = rows.layout().key_of(|col| cells[col].int(), Some(tid));
        let head = RowHead { tid, ..RowHead::default() };
        let row = CellRow::<&[_]> { cells: &cells, elems: &[] };
        rows.push(head, key.unwrap(), &row).unwrap();
    }
    rows
}

fn ints(rows: &Rows, col: usize) -> Vec<i64> {
    (0..rows.len()).filter_map(|row| rows.column(col).int(row)).collect()
}

fn runs(values: &[i64]) -> usize {
    values.chunk_by(|a, b| a == b).count()
}

#[test]
fn few_values_gather_within_equal_keys() {
    let mut rows = rows_of(1, 1000, |at| [at / 250, at % 5]);
    let keys = ints(&rows, 0);
    let done = rows.cluster(&RunLengths, &POLICY, None).unwrap();
    assert!(done.moved);
    assert_eq!(ints(&rows, 0), keys);
    assert_eq!(runs(&ints(&rows, 1)), 4 * 5 - 3);
    let again = rows.cluster(&RunLengths, &POLICY, None).unwrap();
    assert_eq!(again, Clustered::default());
}

#[test]
fn rows_stay_where_no_order_pays() {
    let cases: [(&str, Rows, ClusterPolicy<'_>); 4] = [
        ("few rows", rows_of(1, 255, |at| [0, at % 5]), POLICY),
        ("short runs", rows_of(1, 900, |at| [at / 3, at % 5]), POLICY),
        ("gathered", rows_of(1, 900, |at| [0, at / 300]), POLICY),
        ("random values", rows_of(1, 900, |at| [0, at % 5]), ClusterPolicy { random: &[1], ..POLICY }),
    ];
    for (name, mut rows, policy) in cases {
        let done = rows.cluster(&RunLengths, &policy, None).unwrap();
        assert_eq!(done, Clustered::default(), "{name}");
        assert!(rows.tids().is_sorted(), "{name}");
    }
}

#[test]
fn granules_span_less_of_both_columns() {
    let scatter = |at: i64| [at * 7919 % 4096, at * 104_729 % 4099];
    let span = |rows: &Rows, col| {
        let values = ints(rows, col);
        let granules = values.chunks(512).map(|granule| {
            let bounds = granule.iter().min().zip(granule.iter().max());
            bounds.map_or(0, |(min, max)| max - min)
        });
        granules.sum::<i64>()
    };
    let mut rows = rows_of(0, 4096, scatter);
    let before = [span(&rows, 0), span(&rows, 1)];
    let policy = ClusterPolicy { prune: true, ..POLICY };
    let done = rows.cluster(&RunLengths, &policy, None).unwrap();
    assert!(done.moved && done.cross_granule);
    for col in 0..2 {
        assert!(span(&rows, col) * 3 < before[col] * 2, "column {col}");
    }
}

#[test]
fn a_gate_stops_measuring_what_does_not_pay() {
    let mut gate = ClusterGate::default();
    for _ in 0..5 {
        let mut rows = rows_of(1, 600, |at| [0, at / 200]);
        rows.cluster(&RunLengths, &POLICY, Some(&mut gate)).unwrap();
    }
    let expected = ClusterGate { probes: 2, since: 3, moved: false };
    assert_eq!(gate, expected);
}
