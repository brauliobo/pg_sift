//! Slices of rows that wait for their part: what is written comes back, merges keep the order, and the plan of the
//! merges keeps to the budget.

mod common;

use std::rc::Rc;

use common::PackingHost;
use sift_alloc::{Budget, BudgetVec};
use sift_f2_l0::rows::{Cell, CellRow, Kind, Layout, Limits, RowHead, RowSource, Rows, SortKey, Value};
use sift_f2_l0::stage::{
    Encoder, FANIN_CAP, Merge, Order, Reducer, RowDel, STAGE_CHUNK_ROWS, SliceSize, SliceStore, claim_order,
    cursor_bytes, merge_fanin, own_files, reduce, slice_head,
};
use sift_f2_l0::wire::{FROZEN_XID, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_host::SiftError;

const BY_KEY: Order = Order { has_tid: true, is_in_keys: true };
const BY_COLUMNS: Order = Order { has_tid: true, is_in_keys: false };

/// Slices in one string of bytes for each file.
#[derive(Default)]
struct Files(Vec<Vec<u8>>);

impl SliceStore for &Files {
    type At = (usize, usize);
    fn read(&mut self, at: &mut Self::At, to: &mut [u8]) -> Result<usize, SiftError> {
        let rest = &self.0[at.0][at.1..];
        let read = rest.len().min(to.len());
        to[..read].copy_from_slice(&rest[..read]);
        at.1 += read;
        Ok(read)
    }
}

fn budget() -> Budget {
    Budget::new(1 << 30)
}

fn all_cols(layout: &Layout) -> Vec<usize> {
    (0..layout.ncols()).collect()
}

fn numbers(cols: usize) -> Rc<Layout> {
    Rc::new(Layout::new(vec![Kind::Int; cols], vec![], vec![SortKey { col: 0, flags: 0 }]))
}

/// Rows of numbers, the first of which is the sort column.
fn number_rows(layout: &Rc<Layout>, keys: impl Iterator<Item = i64>, value: impl Fn(i64, usize) -> i64) -> Rows {
    let mut rows = Rows::new(Rc::clone(layout), Limits::default(), budget()).unwrap();
    for key in keys {
        let number = |col| if col == 0 { key } else { value(key, col) };
        let cells: Vec<_> = (0..layout.ncols()).map(|col| Cell::new(Value::Int(number(col)))).collect();
        let tid = key as u64 + 1;
        let bound = layout.key_of(|col| cells[col].int(), Some(tid)).unwrap();
        let head = RowHead { tid, xmin: FROZEN_XID, ..RowHead::default() };
        rows.push(head, bound, &CellRow::<Vec<Cell<'_>>> { cells: &cells, elems: &[] }).unwrap();
    }
    rows
}

/// Rows with a key, a text, a float, and a list of texts with payloads; every fifth key and text is null.
fn mixed_rows(layout: &Rc<Layout>, count: usize, seed: usize) -> Rows {
    let mut rows = Rows::new(Rc::clone(layout), Limits::default(), budget()).unwrap();
    for row in 0..count {
        let at = row * 7 + seed;
        let text = "text".repeat(at % 9);
        let or_null = |value| if at.is_multiple_of(5) { Cell::NULL } else { Cell::new(value) };
        let tagged = |mut cell: Cell<'static>| {
            (cell.tag, cell.payload) = if at.is_multiple_of(3) { (4, &b"payload"[..]) } else { (0, &[][..]) };
            cell
        };
        let elems: Vec<_> = (0..at % 4).map(|elem| tagged(Cell::new(Value::Text(&b"element"[..elem])))).collect();
        let cells = [
            or_null(Value::Int(at as i64 % 50 - 9)),
            or_null(Value::Text(text.as_bytes())),
            Cell::new(Value::Float(at as f64 / 3.0)),
            Cell::new(Value::Int(elems.len() as i64)),
            Cell::NULL,
        ];
        let tid = at as u64 + 1;
        let bound = layout.key_of(|col| cells[col].int(), Some(tid)).unwrap();
        let head = RowHead { tid, xmin: 5 + row as u32 % 2, cmin: row as u32 % 3, subxid: 0 };
        rows.push(head, bound, &CellRow { cells: &cells, elems: &[vec![], vec![], vec![], vec![], elems] }).unwrap();
    }
    rows
}

fn mixed(flags: u8) -> Rc<Layout> {
    let kinds = vec![Kind::Int, Kind::Text, Kind::Float, Kind::Int, Kind::Text];
    let sort = vec![SortKey { col: 0, flags }, SortKey { col: 1, flags }];
    Rc::new(Layout::new(kinds, vec![None, None, None, None, Some(3)], sort))
}

fn write_slice(rows: &Rows, perm: &[i32], dels: &[RowDel]) -> (Vec<u8>, usize) {
    let mut to = BudgetVec::new(rows.budget()).unwrap();
    let mut encoder = Encoder::new(rows.budget()).unwrap();
    let raw = encoder.slice(&PackingHost, (rows, &all_cols(rows.layout())), &perm, dels, &mut to).unwrap();
    (to.to_vec(), raw)
}

type Read = (Rows, Vec<RowDel>, Vec<usize>);

/// The rows of a merge of the slices at the start of `files`, the deletes among them, and the slices as they end.
fn read_back(layout: &Rc<Layout>, order: Order, files: &Files, ahead: usize) -> Result<Read, SiftError> {
    let inputs = (0..files.0.len()).map(|file| ((file, 0), ahead));
    let budget = budget();
    let mut merge = Merge::new((files, PackingHost, |_: &_| 0), (layout, order), inputs, &budget)?;
    let mut rows = Rows::new(Rc::clone(layout), Limits::default(), self::budget())?;
    let (mut dels, mut ended) = (Vec::new(), Vec::new());
    while let Some((top, _)) = merge.top() {
        dels.extend(top.deleted().map(|(xmax, cmax)| RowDel { row: rows.len() as u32, xmax, cmax }));
        let size = |cell: Cell<'_>| {
            cell.payload.len()
                + match cell.value {
                    Some(Value::Text(text)) => text.len(),
                    _ => 0,
                }
        };
        let mut bytes = layout.top().iter().map(|&col| size(top.cell(col))).sum::<usize>();
        for (group, members) in layout.groups().iter().enumerate() {
            for &col in &members.members {
                bytes += (0..top.elem_count(group)).map(|i| size(top.elem(group, col, i))).sum::<usize>();
            }
        }
        assert_eq!(top.text_bytes(), bytes);
        rows.push(top.head(), *top.key(), top)?;
        ended.extend(merge.advance()?);
    }
    Ok((rows, dels, ended))
}

fn assert_same(rows: &Rows, order: impl Iterator<Item = usize>, read: &Rows) {
    let layout = rows.layout();
    for (at, row) in order.enumerate() {
        assert_eq!(
            (rows.tids()[row], rows.xmins()[row], rows.cmins()[row]),
            (read.tids()[at], read.xmins()[at], read.cmins()[at])
        );
        assert_eq!(rows.keys()[row], read.keys()[at]);
        let (from, to) = (rows.row(row), read.row(at));
        for &col in layout.top() {
            assert_eq!(from.cell(col), to.cell(col));
        }
        for (group, of) in layout.groups().iter().enumerate() {
            let elems = 0..from.cell(of.col).elem_count();
            assert!(
                elems
                    .clone()
                    .all(|elem| of.members.iter().all(|&col| from.elem(group, col, elem) == to.elem(group, col, elem)))
            );
        }
    }
}

#[test]
fn a_slice_gives_back_its_rows_in_the_order_they_were_taken() {
    let layout = mixed(0);
    for count in [1, 40, 1000, 3 * STAGE_CHUNK_ROWS] {
        let rows = mixed_rows(&layout, count, 0);
        let perm = rows.sort_perm().unwrap();
        let dels: Vec<_> =
            (0..count as u32).step_by(7).map(|row| RowDel { row, xmax: row + 9, cmax: row % 5 }).collect();
        let (bytes, raw) = write_slice(&rows, &perm, &dels);
        assert!(count < 1000 || raw > bytes.len());
        for ahead in [0, 100, 65_536] {
            let (read, read_dels, ended) = read_back(&layout, BY_COLUMNS, &Files(vec![bytes.clone()]), ahead).unwrap();
            assert_eq!((read.len(), &read_dels, ended), (count, &dels, vec![0]));
            assert_same(&rows, perm.iter().map(|&row| row as usize), &read);
        }
    }
}

#[test]
fn a_slice_written_chunk_by_chunk_reads_like_one_written_whole() {
    let layout = numbers(3);
    let rows = number_rows(&layout, 0..1000, |key, col| key << (col * 20));
    let mut encoder = Encoder::new(rows.budget()).unwrap();
    let mut to = BudgetVec::collect(rows.budget(), 0, slice_head()).unwrap();
    for (start, dels) in [(0, vec![RowDel { row: 499, xmax: 7, cmax: 1 }]), (500, vec![])] {
        let take = start..start + 500;
        encoder.chunk(&PackingHost, (&rows, &[0, 1, 2]), (&take, 0), &dels, &mut to).unwrap();
    }
    encoder.end(&mut to).unwrap();
    let (read, dels, _) = read_back(&layout, BY_KEY, &Files(vec![to.to_vec()]), 4096).unwrap();
    assert_eq!((read.len(), dels), (1000, vec![RowDel { row: 499, xmax: 7, cmax: 1 }]));
    assert_same(&rows, 0..1000, &read);
}

#[test]
fn a_slice_of_the_key_columns_holds_no_others() {
    let layout = mixed(0);
    let rows = mixed_rows(&layout, 300, 1);
    let mut to = BudgetVec::new(rows.budget()).unwrap();
    let mut encoder = Encoder::new(rows.budget()).unwrap();
    encoder.slice(&PackingHost, (&rows, &[1, 0]), &(0..300), &[], &mut to).unwrap();
    let keys = Rc::new(Layout::new(vec![Kind::Text, Kind::Int], vec![], vec![]));
    let (read, ..) =
        read_back(&keys, Order { has_tid: false, is_in_keys: true }, &Files(vec![to.to_vec()]), 0).unwrap();
    assert!((0..300).all(|row| read.cell(0, row) == rows.cell(1, row) && read.cell(1, row) == rows.cell(0, row)));
}

#[test]
fn a_merge_puts_the_rows_of_its_slices_in_one_order() {
    for flags in [0, SIFT_KEY_DESC as u8, SIFT_KEY_NULLS_FIRST as u8, (SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST) as u8] {
        let layout = mixed(flags);
        for slices in [1, 2, 3, 5, 7] {
            let parts: Vec<_> = (0..slices).map(|part| mixed_rows(&layout, 100 + part * 30, part)).collect();
            let mut all = Rows::new(Rc::clone(&layout), Limits::default(), budget()).unwrap();
            for part in &parts {
                (0..part.len()).for_each(|row| all.copy_row(part, row, part.xmins()[row], part.cmins()[row]).unwrap());
            }
            let files = Files(parts.iter().map(|part| write_slice(part, &part.sort_perm().unwrap(), &[]).0).collect());
            let (read, _, mut ended) = read_back(&layout, BY_COLUMNS, &files, 4096).unwrap();
            ended.sort_unstable();
            assert_eq!((read.len(), ended), (all.len(), (0..slices).collect()));
            assert_same(&all, all.sort_perm().unwrap().iter().map(|&row| row as usize), &read);
        }
    }
}

#[test]
fn rows_of_a_lower_epoch_come_first_and_equal_rows_stay_with_their_slice() {
    let layout = Rc::new(Layout::new(vec![Kind::Int; 2], vec![], vec![SortKey { col: 0, flags: 0 }]));
    let slices =
        [number_rows(&layout, [4, 9].into_iter(), |_, _| 1), number_rows(&layout, [1, 4].into_iter(), |_, _| 0)];
    let files = Files(slices.iter().map(|rows| write_slice(rows, &[0, 1], &[]).0).collect());
    let read = |by_epoch: bool| {
        let epoch_of = move |row: &sift_f2_l0::stage::Cursor<_>| if by_epoch { row.cell(1).int().unwrap() } else { 0 };
        let order = Order { has_tid: false, is_in_keys: true };
        let inputs = [((0, 0), 0), ((1, 0), 0)];
        let budget = budget();
        let mut merge = Merge::new((&files, PackingHost, epoch_of), (&layout, order), inputs, &budget).unwrap();
        let mut rows = Vec::new();
        while let Some((top, epoch)) = merge.top() {
            rows.push((epoch, top.cell(0).int().unwrap(), top.cell(1).int().unwrap()));
            merge.advance().unwrap();
        }
        rows
    };
    assert_eq!(read(true), [(0, 1, 0), (0, 4, 0), (1, 4, 1), (1, 9, 1)]);
    assert_eq!(read(false), [(0, 1, 0), (0, 4, 0), (0, 4, 1), (0, 9, 1)]);
}

#[test]
fn a_damaged_slice_is_an_error() {
    let layout = numbers(2);
    let rows = number_rows(&layout, 0..50, |key, _| key * key);
    let (bytes, _) = write_slice(&rows, &(0..50).collect::<Vec<_>>(), &[]);
    for end in 0..bytes.len() {
        assert!(read_back(&layout, BY_KEY, &Files(vec![bytes[..end].to_vec()]), 0).is_err());
    }
    let other = [&[!bytes[0]], &bytes[1..]].concat();
    assert!(read_back(&layout, BY_KEY, &Files(vec![other]), 0).is_err());
}

#[test]
fn parts_merge_bucket_by_bucket_the_heaviest_first() {
    let weights = [1, 10, 2, 30, 5, 4, 3, 7, 8, 6, 9, 11];
    let claims = claim_order(&weights, 4);
    assert_eq!(claims.order, [3, 11, 7, 1, 9, 5, 8, 4, 0, 10, 6, 2]);
    assert!((0..64).all(|bucket| claims.of_bucket[bucket] == if bucket < 4 { 3 } else { 0 }));
    let held = |order: &[u32]| {
        let (mut live, mut left) = (weights.iter().sum::<u64>(), [3; 4]);
        let mut area = 0;
        for &part in order {
            area += live;
            let bucket = part as usize % 4;
            left[bucket] -= 1;
            live -= if left[bucket] == 0 { weights.iter().skip(bucket).step_by(4).sum() } else { 0 };
        }
        area
    };
    let mut heaviest: Vec<u32> = (0..12).collect();
    heaviest.sort_by_key(|&part| std::cmp::Reverse(weights[part as usize]));
    assert!(held(&claims.order) < held(&heaviest) * 3 / 4);
}

#[test]
fn a_merge_reads_as_many_slices_as_the_budget_holds_cursors() {
    let layout = numbers(8);
    let fanin = |budget: usize, slices: usize, (rows, raw), spilled| {
        let size = cursor_bytes(&layout, SliceSize { rows, dels: 0, raw });
        merge_fanin(budget, std::iter::repeat_n(size, slices), spilled, FANIN_CAP)
    };
    assert_eq!(fanin(1 << 20, 5000, (10, 1000), true), 42);
    assert_eq!(fanin(64 << 20, 1000, (100, 8192), true), 1000);
    assert_eq!(fanin(64 << 20, 5000, (100, 8192), true), 1455);
    assert_eq!(fanin(512 << 20, 5000, (STAGE_CHUNK_ROWS, 1 << 20), true), 209);
    let long = (STAGE_CHUNK_ROWS, 132_000);
    assert_eq!(fanin(128 << 10, 4368, long, true), 16);
    assert_eq!(fanin(128 << 10, 4368, long, false), FANIN_CAP);
    assert_eq!(fanin(128 << 10, 9, long, true), 9);
}

#[test]
fn cursors_open_no_more_files_than_the_server_leaves_them() {
    let cases = [(1 << 30, 10, 1000, 10), (1 << 30, 4000, 1000, 500), (128 << 10, 4000, 1000, 16)];
    let few = [(1 << 30, 4000, 20, 10), (1 << 30, 4000, 1, 1)];
    for (budget, slices, safe, files) in cases.into_iter().chain(few) {
        assert_eq!(own_files(budget, slices, safe), files);
    }
}

/// Slice `at` of `slices` holds every `slices`-th row; past the key, wide numbers of four that repeat.
fn striped(layout: &Rc<Layout>, slices: usize, at: usize, rows: usize) -> Rows {
    let keys = (0..rows).map(|row| (row * slices + at) as i64);
    number_rows(layout, keys, |key, col| ((key / slices as i64 + col as i64) % 4) << 52)
}

#[test]
fn cursors_over_slices_that_compress_well_fit_the_budget() {
    let (layout, limit, slices) = (numbers(8), 40 << 20, 96);
    let (bytes, raw) = write_slice(
        &striped(&layout, slices, 0, STAGE_CHUNK_ROWS),
        &(0..STAGE_CHUNK_ROWS as i32).collect::<Vec<_>>(),
        &[],
    );
    assert!(raw > bytes.len() * 4);
    let size = cursor_bytes(&layout, SliceSize { rows: STAGE_CHUNK_ROWS, dels: 0, raw });
    let fanin = merge_fanin(limit, std::iter::repeat_n(size, slices), true, FANIN_CAP);
    assert!((16..slices).contains(&fanin));
    let files = Files(vec![bytes]);
    let budget = Budget::new(limit);
    let inputs = std::iter::repeat_n(((0, 0), 65_536), fanin);
    let merge = Merge::new((&files, PackingHost, |_: &_| 0), (&layout, BY_KEY), inputs, &budget).unwrap();
    assert!(merge.top().is_some() && budget.peak() <= limit);
}

#[derive(Copy, Clone, Debug)]
struct Slice {
    file: usize,
    at: usize,
    size: SliceSize,
}

/// Merges slices of numbers; files 0 and 1 are those of the passes, the later ones hold what was staged.
struct NumberMerges {
    layout: Rc<Layout>,
    files: Files,
    budget: usize,
}

impl NumberMerges {
    fn new(slices: usize, rows: usize, budget: usize) -> (Self, Vec<Slice>) {
        let layout = numbers(8);
        let mut files = vec![vec![], vec![]];
        let take: Vec<i32> = (0..rows as i32).collect();
        let slices = (0..slices).map(|at| {
            let (bytes, raw) = write_slice(&striped(&layout, slices, at, rows), &take, &[]);
            files.push(bytes);
            Slice { file: at + 2, at: 0, size: SliceSize { rows, dels: 0, raw } }
        });
        let slices = slices.collect();
        (Self { layout, files: Files(files), budget }, slices)
    }

    fn keys(&self, slices: &[Slice]) -> Vec<i64> {
        let inputs = slices.iter().map(|slice| ((slice.file, slice.at), 4096));
        let of_merge = (&self.files, PackingHost, |_: &_| 0);
        let budget = budget();
        let mut merge = Merge::new(of_merge, (&self.layout, BY_KEY), inputs, &budget).unwrap();
        let mut keys = Vec::new();
        while let Some((top, _)) = merge.top() {
            keys.push(top.cell(0).int().unwrap());
            merge.advance().unwrap();
        }
        keys
    }
}

impl Reducer for NumberMerges {
    type Slice = Slice;
    fn fanin(&self, slices: &[Slice]) -> usize {
        let cursors = slices.iter().map(|slice| cursor_bytes(&self.layout, slice.size));
        merge_fanin(self.budget, cursors, true, FANIN_CAP)
    }
    fn begin_pass(&mut self, file: usize) {
        self.files.0[file].clear();
    }
    fn merge(&mut self, slices: &[Slice], file: usize) -> Result<Slice, SiftError> {
        assert!(slices.iter().all(|slice| slice.file != file), "a pass reads the file it writes");
        let keys = self.keys(slices);
        let rows = number_rows(&self.layout, keys.into_iter(), |key, col| key + col as i64);
        let (bytes, _) = write_slice(&rows, &(0..rows.len() as i32).collect::<Vec<_>>(), &[]);
        let at = self.files.0[file].len();
        self.files.0[file].extend(bytes);
        let raw = slices.iter().map(|slice| slice.size.raw).sum();
        Ok(Slice { file, at, size: SliceSize { rows: rows.len(), dels: 0, raw } })
    }
    fn is_in(&self, slice: &Slice, file: usize) -> bool {
        slice.file == file
    }
}

#[test]
fn passes_of_a_fixed_fanin_leave_the_slices_of_their_schedule() {
    let cases = [
        (16, 4, "0000"),
        (17, 4, "100w"),
        (64, 4, "1111"),
        (65, 4, "011w"),
        (9, 3, "000"),
        (28, 3, "01w"),
        (31, 3, "011"),
        (10, 2, "01"),
        (19, 2, "10"),
        (30, 3, "011"),
    ];
    for (count, fanin, files) in cases {
        let (mut merges, mut slices) = NumberMerges::new(count, 15, 40 << 20);
        reduce(&mut merges, &mut slices, fanin).unwrap();
        let left: String = slices.iter().map(|slice| ["0", "1", "w"][slice.file.min(2)]).collect();
        assert_eq!(left, files, "{count} slices at fan-in {fanin}");
        assert!(slices.iter().all(|slice| merges.keys(&[*slice]).len() == slice.size.rows));
        assert!(merges.keys(&slices).into_iter().eq(0..count as i64 * 15));
    }
}

#[test]
fn a_fanin_that_narrows_moves_the_slices_out_of_the_file_written_next() {
    let (mut merges, mut slices) = NumberMerges::new(480, 15, 2000 << 10);
    reduce(&mut merges, &mut slices, 20).unwrap();
    assert!(slices.len() <= merges.fanin(&slices));
    assert!(merges.keys(&slices).into_iter().eq(0..480 * 15));
}
