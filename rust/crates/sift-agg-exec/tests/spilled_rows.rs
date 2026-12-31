use sift_abi::agg::{SIFT_VEC_LEN, SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_I64, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW};
use sift_agg_exec::spilled_rows::{Cell, ColumnKind, RowBatch, RowReader, RowWriter, Spread, must_sort};

const BASE: u64 = 1 << 40;

fn kind(vtype: u32) -> ColumnKind {
    ColumnKind { vtype, scale: 2, ..ColumnKind::default() }
}

fn cell(kind: ColumnKind, value: Option<&[u8]>) -> Option<Cell<'_>> {
    Some(Cell { kind, value, nan: false })
}

fn record(set: u16, cells: &[Option<Cell<'_>>]) -> Vec<u8> {
    let mut row = RowWriter::default();
    row.start(set);
    cells.iter().for_each(|&cell| row.put(cell).unwrap());
    row.finish().unwrap().to_vec()
}

fn push(batch: &mut RowBatch, record: &[u8]) {
    assert!(batch.push(record).unwrap());
}

#[test]
fn a_row_reads_back_as_it_was_written() {
    let by_ref = ColumnKind { vtype: SVEC_DATUM, scale: 0, typid: 1700, typlen: -1, typbyval: false };
    let cells = [
        None,
        cell(kind(SVEC_BOOL), Some(&[1])),
        cell(kind(SVEC_I32), Some(&[1, 2, 3, 4])),
        cell(kind(SVEC_NUM256), Some(&[7; 32])),
        cell(kind(SVEC_STRVIEW), Some(b"")),
        cell(kind(SVEC_STRVIEW), Some(b"a longer piece of text")),
        cell(by_ref, Some(&[9; 21])),
        cell(by_ref, None),
        Some(Cell { kind: kind(SVEC_NUM128), value: None, nan: true }),
    ];
    let record = record(3, &cells);
    let mut row = RowReader::new(&record).unwrap();
    assert_eq!(row.set, 3);
    assert!(cells.iter().all(|cell| row.cell().unwrap() == *cell));
    assert!(row.cell().is_err());
}

#[test]
fn a_damaged_row_is_an_error() {
    let whole = record(0, &[cell(kind(SVEC_STRVIEW), Some(b"some text"))]);
    for len in 0..whole.len() {
        assert!(RowReader::new(&whole[..len]).and_then(|mut row| row.cell()).is_err(), "{len} bytes");
        assert!(RowBatch::new(1, None).push(&whole[..len]).is_err(), "{len} bytes");
    }
}

#[test]
fn a_batch_holds_the_values_of_its_rows() {
    let by_ref = ColumnKind { vtype: SVEC_DATUM, typid: 25, typlen: -1, ..ColumnKind::default() };
    let text: Vec<String> = (0..20).map(|n| "x".repeat(n)).collect();
    let mut batch = RowBatch::new(6, None);
    for (n, text) in text.iter().enumerate() {
        let some = |value: Vec<u8>| (n % 3 != 1).then_some(value);
        let (small, int, big) = (some(vec![1]), some((n as u32).to_le_bytes().to_vec()), some(vec![n as u8; 16]));
        let bytes = some(text.as_bytes().to_vec());
        let row = [
            cell(kind(SVEC_BOOL), small.as_deref()),
            cell(kind(SVEC_I32), int.as_deref()),
            Some(Cell { kind: kind(SVEC_NUM128), value: big.as_deref(), nan: n == 4 }),
            cell(kind(SVEC_STRVIEW), Some(text.as_bytes())),
            cell(by_ref, bytes.as_deref()),
            None,
        ];
        push(&mut batch, &record(2, &row));
    }
    assert_eq!((batch.rows(), batch.set()), (20, 2));
    let rows = batch.rows();
    let mut long = Vec::new();
    let columns = batch.columns().iter_mut().map(|column| {
        column.finish(rows, |words| {
            long = words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>();
            BASE
        })
    });
    let mut columns = columns.collect::<Vec<_>>().into_iter();
    let bytes = |words: &[u64]| words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>();

    let bools = columns.next().unwrap().unwrap();
    let valid = bools.valid.unwrap();
    assert!((0..rows).all(|n| (valid[0] >> n & 1 != 0) == (n % 3 != 1)));
    assert!(bytes(bools.words).iter().take(rows).enumerate().all(|(n, &value)| value == u8::from(n % 3 != 1)));
    let ints = bytes(columns.next().unwrap().unwrap().words);
    assert!((0..rows).all(|n| ints[n * 4] == if n % 3 != 1 { n as u8 } else { 0 }));
    let wide = columns.next().unwrap().unwrap();
    assert_eq!(wide.nan.unwrap()[0], 1 << 4);
    assert!((0..rows).filter(|n| n % 3 != 1).all(|n| bytes(&wide.words[n * 2..][..2]) == [n as u8; 16]));

    let views = columns.next().unwrap().unwrap();
    assert!(views.valid.is_none() && views.nan.is_none());
    for (view, text) in views.words.chunks_exact(2).zip(&text) {
        let view_bytes = bytes(view);
        assert_eq!(view[0] as u32 as usize, text.len());
        if text.len() <= 12 {
            assert_eq!(&view_bytes[4..][..text.len()], text.as_bytes());
        } else {
            let at = view[1] - BASE;
            assert_eq!((&view_bytes[4..8], at % 8), (&b"xxxx"[..], 0));
        }
    }
    let values = columns.next().unwrap().unwrap();
    for n in (0..rows).filter(|n| n % 3 != 1) {
        let at = (values.words[n] - BASE) as usize;
        assert_eq!((at % 8, &long[at..][..n]), (0, text[n].as_bytes()));
    }
    assert!(columns.next().unwrap().is_none());
}

#[test]
fn a_batch_ends_before_a_row_that_does_not_fit() {
    let int = |set, kind| record(set, &[cell(kind, Some(&[0; 8]))]);
    let first = int(0, kind(SVEC_I64));
    let mut batch = RowBatch::new(1, Some(0));
    push(&mut batch, &first);
    let others = [int(1, kind(SVEC_I64)), int(0, ColumnKind { scale: 3, ..kind(SVEC_I64) }), record(0, &[None])];
    assert!(others.iter().all(|other| !batch.push(other).unwrap()));
    assert!(!batch.push(&record(0, &[cell(kind(SVEC_STRVIEW), Some(&[b'x'; 16 * 1024]))])).unwrap());
    (1..SIFT_VEC_LEN.min(16 * 1024 / first.len())).for_each(|_| push(&mut batch, &first));
    assert!(!batch.push(&first).unwrap());
    batch.clear();
    push(&mut batch, &others[0]);
    assert_eq!((batch.rows(), batch.set()), (1, 1));
}

#[test]
fn a_refused_row_leaves_the_batch_as_it_was() {
    let (small, text) = (kind(SVEC_BOOL), b"a text that is stored apart".as_slice());
    let row = |last: i16| {
        let last = ColumnKind { scale: last, ..kind(SVEC_I64) };
        record(0, &[cell(small, Some(&[1])), cell(kind(SVEC_STRVIEW), Some(text)), cell(last, Some(&[5; 8]))])
    };
    for refused in [false, true] {
        let mut batch = RowBatch::new(3, None);
        push(&mut batch, &row(1));
        assert!(!refused || !batch.push(&row(2)).unwrap());
        let last = ColumnKind { scale: 1, ..kind(SVEC_I64) };
        push(&mut batch, &record(0, &[cell(small, None), cell(kind(SVEC_STRVIEW), None), cell(last, None)]));
        let mut long = 0;
        let mut columns = batch.columns().iter_mut().map(|column| {
            let column = column.finish(2, |words| {
                long += words.len();
                BASE
            });
            column.unwrap()
        });
        let (bools, texts, ints) = (columns.next().unwrap(), columns.next().unwrap(), columns.next().unwrap());
        assert_eq!((bools.words[0], &bools.valid.unwrap()[..2]), (1, &[1, 0][..]));
        assert_eq!((texts.words[0] as u32 as usize, &texts.words[2..4]), (text.len(), &[0, 0][..]));
        assert_eq!(ints.words[..2], [0x0505_0505_0505_0505, 0]);
        drop(columns);
        assert_eq!(long, text.len().div_ceil(8));
    }
}

#[test]
fn the_budget_sets_how_rows_are_spread() {
    let spread = |files, buffer| Spread { files, buffer };
    let cases = [
        (Some(0), spread(2, 1024)),
        (Some(64 * 1024), spread(2, 1024)),
        (Some(4 << 20), spread(32, 32 * 1024)),
        (None, spread(32, 32 * 1024)),
    ];
    cases.iter().for_each(|&(budget, spread)| assert_eq!(Spread::new(budget), spread, "{budget:?}"));

    let files = spread(32, 0);
    let keys = (0..1000).filter(|&key| files.file(key, 0) == 0);
    let again: std::collections::BTreeSet<_> = keys.map(|key| files.file(key, 1)).collect();
    assert!(again.len() > 10);
}

#[test]
fn a_file_that_spreading_does_not_split_is_sorted() {
    let cases = [(1, 10, 100, false), (1, 74, 100, false), (1, 75, 100, true), (6, 1, 100, true)];
    cases.iter().for_each(|&(level, rows, before, sort)| assert_eq!(must_sort(level, rows, before), sort));
}
