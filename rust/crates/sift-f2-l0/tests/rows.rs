use std::ops::Range;
use std::rc::Rc;

use sift_alloc::{Budget, BudgetVec};
use sift_f2_l0::batch_wire::BatchHeader;
use sift_f2_l0::rows::batch::{GranuleBatch, Pick, batch_tids, encode_batches};
use sift_f2_l0::rows::{
    Cell, CellRow, ColumnSource, GranuleReader, Kind, Layout, Limits, RowHead, Rows, SortKey, Value,
};
use sift_host::SiftError;

/// Finds the same rows in every granule.
struct SameRows(Rows);

impl GranuleReader for SameRows {
    fn rows<'a>(&'a mut self, _: &'a [u8], _: &'a Pick<'_>) -> Result<(Vec<RowHead>, impl ColumnSource), SiftError> {
        Ok((heads(&self.0), ByColumn { rows: &self.0, short: None }))
    }
    fn tids(&mut self, _: &[u8]) -> Result<Vec<u64>, SiftError> {
        Ok(self.0.tids().to_vec())
    }
}

fn heads(rows: &Rows) -> Vec<RowHead> {
    rows.tids().iter().map(|&tid| RowHead { tid, xmin: 3, ..RowHead::default() }).collect()
}

fn no_granule(_: Range<usize>) -> Result<GranuleBatch, SiftError> {
    Ok(None)
}

fn layout() -> Rc<Layout> {
    let kinds = vec![Kind::Int, Kind::Text, Kind::Int, Kind::Float];
    let parents = vec![None, None, None, Some(2)];
    Rc::new(Layout::new(kinds, parents, vec![SortKey { col: 0, flags: 0 }]))
}

fn push(rows: &mut Rows, tid: u64, xmin: u32, number: i64, text: &[u8], elems: &[f64]) -> Result<(), SiftError> {
    let cells = [
        Cell::new(Value::Int(number)),
        Cell::new(Value::Text(text)),
        Cell::new(Value::Int(elems.len() as i64)),
        Cell::NULL,
    ];
    let elems = elems.iter().map(|&value| Cell::new(Value::Float(value))).collect();
    let key = rows.layout().key_of(|col| cells[col].int(), Some(tid))?;
    let head = RowHead { tid, xmin, ..RowHead::default() };
    rows.push(head, key, &CellRow { cells: &cells, elems: &[vec![], vec![], vec![], elems] })
}

fn three_rows() -> Rows {
    let mut rows = Rows::new(layout(), Limits::default(), Budget::new(1 << 30)).unwrap();
    push(&mut rows, 30, 3, 9, b"nine", &[1.0, 2.0]).unwrap();
    push(&mut rows, 10, 3, 5, b"", &[]).unwrap();
    push(&mut rows, 20, 3, 5, b"five", &[3.0]).unwrap();
    rows
}

fn floats(rows: &Rows) -> Vec<Option<Value<'_>>> {
    (0..rows.column(3).len()).map(|at| rows.cell(3, at).value).collect()
}

#[test]
fn sort_moves_elements_with_their_rows() {
    let mut rows = three_rows();
    assert!(rows.sort().unwrap());
    assert_eq!(rows.tids(), [10, 20, 30]);
    assert_eq!(rows.starts(0), [0, 0, 1, 3]);
    assert_eq!(floats(&rows), [3.0, 1.0, 2.0].map(|value| Some(Value::Float(value))));
    assert!(!rows.sort().unwrap());
}

#[test]
fn a_dropped_row_takes_its_elements_along() {
    let mut rows = three_rows();
    assert_eq!(rows.drop_if(|rows, row| rows.tids()[row] == 30).unwrap(), 1);
    assert_eq!((rows.tids(), rows.starts(0)), (&[10, 20][..], &[0, 0, 1][..]));
    assert_eq!(floats(&rows), [Some(Value::Float(3.0))]);
    assert_eq!(rows.cell(1, 1).value, Some(Value::Text(b"five")));
    assert!(rows.swap_remove(0).is_err());
}

#[test]
fn the_first_rows_go_with_their_elements() {
    let mut rows = three_rows();
    rows.drop_first(0);
    assert_eq!(rows.tids(), [30, 10, 20]);
    rows.drop_first(1);
    assert_eq!((rows.tids(), rows.starts(0)), (&[10, 20][..], &[0, 0, 1][..]));
    assert_eq!(floats(&rows), [Some(Value::Float(3.0))]);
    assert_eq!(rows.cell(1, 1).value, Some(Value::Text(b"five")));
    push(&mut rows, 40, 3, 7, b"seven", &[4.0]).unwrap();
    rows.drop_first(2);
    assert_eq!((rows.tids(), rows.starts(0)), (&[40][..], &[0, 1][..]));
    assert_eq!((floats(&rows), rows.cell(1, 0).value), (vec![Some(Value::Float(4.0))], Some(Value::Text(b"seven"))));
    rows.drop_first(2);
    assert_eq!((rows.len(), floats(&rows).len()), (0, 0));
}

#[test]
fn a_row_with_other_elements_leaves_those_of_its_neighbors() {
    let mut rows = three_rows();
    let bytes = rows.mem_bytes();
    for (count, starts) in [(3, [0, 3, 3, 4]), (1, [0, 1, 1, 2]), (0, [0, 0, 0, 1])] {
        rows.renew_elems(0, 0, count).unwrap();
        assert_eq!(rows.starts(0), starts);
        let mut expected = vec![None; count];
        expected.push(Some(Value::Float(3.0)));
        assert_eq!(floats(&rows), expected);
    }
    rows.renew_elems(0, 2, 2).unwrap();
    rows.set(3, 1, &Cell { value: Some(Value::Float(4.0)), tag: 7, payload: b"more" }).unwrap();
    assert_eq!(rows.cell(3, 0), Cell::NULL);
    assert_eq!(rows.cell(3, 1), Cell { value: Some(Value::Float(4.0)), tag: 7, payload: b"more" });
    assert_eq!(rows.mem_bytes(), bytes);
}

#[test]
fn clear_keeps_only_the_slots() {
    let mut rows = three_rows();
    let slots = 64 * rows.layout().row_bytes();
    assert!(rows.mem_bytes() > slots);
    rows.clear();
    assert_eq!((rows.len(), rows.mem_bytes(), rows.used_bytes()), (0, slots, 0));
    push(&mut rows, 1, 3, 1, b"one", &[4.0]).unwrap();
    assert_eq!(floats(&rows), [Some(Value::Float(4.0))]);
}

#[test]
fn a_moved_row_has_its_address_in_its_key() {
    let mut rows = three_rows();
    rows.set_tid(1, 77);
    assert_eq!(rows.keys()[1], rows.layout().key_of(|_| Some(5), Some(77)).unwrap());
}

#[test]
fn rows_and_elements_past_the_limits_are_refused() {
    let mut rows = Rows::new(layout(), Limits { rows: 2, elems: 3 }, Budget::new(1 << 30)).unwrap();
    push(&mut rows, 1, 3, 1, b"", &[1.0, 2.0]).unwrap();
    let elems = push(&mut rows, 2, 3, 1, b"", &[1.0, 2.0]).unwrap_err().to_string();
    assert!(elems.contains("a row buffer holds at most 3 elements of a group"), "{elems}");
    assert_eq!(rows.len(), 1);
    push(&mut rows, 2, 3, 1, b"", &[1.0]).unwrap();
    let full = push(&mut rows, 3, 3, 1, b"", &[]).unwrap_err().to_string();
    assert!(full.contains("a row buffer holds at most 2 rows"), "{full}");
    assert!(rows.at_limit(0));
}

#[test]
fn short_runs_are_compact_and_long_ones_granules() {
    let mut rows = Rows::new(layout(), Limits::default(), Budget::new(1 << 30)).unwrap();
    for tid in 0..60 {
        push(&mut rows, tid, if tid < 15 { 3 } else { 4 }, 1, b"text", &[]).unwrap();
    }
    let mut spans = Vec::new();
    let batches = encode_batches(&rows, |span| {
        let end = span.end.min(span.start + 40);
        spans.push(span.start..end);
        Ok(Some((end, BudgetVec::collect(rows.budget(), 104, [1; 104])?)))
    });
    let batches = batches.unwrap().unwrap();
    assert_eq!(spans, [15..55]);
    assert_eq!(batches.len(), 3);
    let header = BatchHeader { nrows: 40, compact: false, bytes: 104, xmin: 4, cmin: 0 };
    assert_eq!(BatchHeader::read(&batches[1]).unwrap(), header);
    assert_eq!((&batches[1][16..56], &batches[1][56..96]), (&rows.keys()[15][..], &rows.keys()[54][..]));
    let tids = |batch: &[u8]| batch_tids(batch, rows.layout(), &mut SameRows(three_rows()));
    assert_eq!(tids(&batches[0]).unwrap(), (0..15).collect::<Vec<_>>());
    assert_eq!(tids(&batches[1]).unwrap(), [30, 10, 20]);
    assert_eq!(tids(&batches[2]).unwrap(), (55..60).collect::<Vec<_>>());
    assert!(encode_batches(&rows, no_granule).unwrap().is_none());
}

#[test]
fn a_compact_batch_keeps_its_bytes() {
    let mut rows = Rows::new(layout(), Limits::default(), Budget::new(1 << 30)).unwrap();
    push(&mut rows, 5, 3, -1, b"ab", &[1.0]).unwrap();
    push(&mut rows, 7, 3, 2, b"", &[]).unwrap();
    let batches = encode_batches(&rows, no_granule).unwrap().unwrap();
    let mut expected = vec![2, 0, 1, 0, 48, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0];
    expected.extend([5, 0, 0, 0, 0, 0, 0, 0]);
    expected.extend([0, 1, 2, b'a', b'b', 2]);
    expected.extend([0, 0, 0, 0, 0, 0, 0, 0xF0, 0x3F]);
    expected.extend([4, 0, 4, 0, 0]);
    expected.resize(48, 0);
    assert_eq!(batches.iter().map(|batch| &batch[..]).collect::<Vec<_>>(), [&expected[..]]);
}

#[test]
fn every_cut_of_a_batch_is_refused() {
    let batch = encode_batches(&three_rows(), no_granule).unwrap().unwrap().remove(0);
    for len in 0..batch.len() {
        let mut out = Rows::new(layout(), Limits::default(), Budget::new(1 << 30)).unwrap();
        let pick = Pick::default();
        assert!(out.append_batch(&batch[..len], &pick, &mut SameRows(three_rows())).is_err());
    }
}

#[test]
fn a_compact_batch_and_a_granule_add_their_rows_to_those_before() {
    let from = three_rows();
    let compact = encode_batches(&from, no_granule).unwrap().unwrap().remove(0);
    let mut granule = vec![0; 104];
    granule[0] = 3;
    granule[4] = 104;
    let mut rows = Rows::new(layout(), Limits::default(), Budget::new(1 << 30)).unwrap();
    for batch in [&compact[..], &granule] {
        rows.append_batch(batch, &Pick::default(), &mut SameRows(three_rows())).unwrap();
    }
    assert_eq!(rows.tids(), [30, 10, 20, 30, 10, 20]);
    assert_eq!((&rows.keys()[..3], &rows.keys()[3..]), (from.keys(), from.keys()));
    assert_eq!(floats(&rows), [floats(&from), floats(&from)].concat());
}

#[test]
fn a_full_budget_refuses_a_row_and_keeps_the_others() {
    let mut rows = Rows::new(layout(), Limits::default(), Budget::new(400_000)).unwrap();
    let text = [b'x'; 1000];
    let full = (0..1000).find_map(|tid| push(&mut rows, tid, 3, 1, &text, &[1.0]).err()).unwrap().to_string();
    assert!(full.contains("budget is full"), "{full}");
    assert!(rows.len() > 200 && rows.budget().peak() <= 400_000);
    assert_eq!(rows.starts(0).len(), rows.len() + 1);
    assert_eq!((rows.keys().len(), rows.column(1).len(), rows.column(3).len()), (rows.len(), rows.len(), rows.len()));
}

/// Gives rows by column again, without the last value of column `short`.
struct ByColumn<'a> {
    rows: &'a Rows,
    short: Option<usize>,
}
impl ColumnSource for ByColumn<'_> {
    fn values(
        &mut self,
        col: usize,
        count: usize,
        put: &mut impl FnMut(&Cell<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let count = count - usize::from(self.short == Some(col));
        (0..count).try_for_each(|at| put(&self.rows.cell(col, at)))
    }
}

#[test]
fn rows_appended_by_column_equal_rows_pushed() {
    let from = three_rows();
    let heads = heads(&from);
    let mut rows = Rows::new(layout(), Limits::default(), Budget::new(1 << 30)).unwrap();
    for short in [None, Some(1), Some(3)] {
        let done = rows.append(&heads, &mut ByColumn { rows: &from, short });
        assert_eq!(done.is_ok(), short.is_none());
        assert_eq!((rows.tids(), rows.keys(), rows.starts(0)), (from.tids(), from.keys(), from.starts(0)));
        assert_eq!(floats(&rows), floats(&from));
        assert_eq!(rows.cell(1, 2), from.cell(1, 2));
    }
}
