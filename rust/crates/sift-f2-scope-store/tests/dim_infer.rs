use core::convert::Infallible;

use sift_f2_scope_store::dim_infer::{
    DimInferHost, DimInferInput, DimPart, DimStrRows, DimStrSink, IntStats, append_dim_dicts, infer_dim_candidates,
    int_dim_card, scan_str_dim,
};
use sift_f2_scope_store::dims_slot_ent_exec::{COLK_SCALAR, COLS_STR, COLT_TEXT, DimColMeta};

#[derive(Default)]
struct Strs {
    max: u32,
    seen: Vec<Vec<u8>>,
}

impl DimStrSink for Strs {
    type Error = Infallible;

    fn max_items(&self) -> u32 {
        self.max
    }

    fn len(&self) -> u32 {
        self.seen.len() as u32
    }

    fn add(&mut self, s: &[u8], allow_overflow: bool) -> Result<bool, Infallible> {
        if self.seen.iter().any(|x| x == s) {
            return Ok(true);
        }
        if self.len() >= self.max {
            return Ok(allow_overflow);
        }
        self.seen.push(s.to_vec());
        Ok(true)
    }
}

/// Parts of one leaf: `None` is skipped, `Some` lists the strings of each granule.
#[derive(Default)]
struct Rows {
    parts: Vec<Option<Vec<Vec<&'static str>>>>,
    stored: Vec<&'static str>,
    open: usize,
    granules_read: u32,
}

impl DimStrRows<Strs> for Rows {
    fn nparts(&self) -> u32 {
        self.parts.len() as u32
    }

    fn open_part(&mut self, part: u32, _: u32, _: bool) -> Result<DimPart, Infallible> {
        self.open = part as usize;
        Ok(match &self.parts[self.open] {
            None => DimPart::Skip,
            Some(g) => DimPart::Granules { len: g.len() as u32 },
        })
    }

    fn add_dictionary(&mut self, _: &mut Strs) -> Result<bool, Infallible> {
        Ok(true)
    }

    fn add_stored(&mut self, code: u32, sink: &mut Strs) -> Result<bool, Infallible> {
        sink.add(self.stored[code as usize].as_bytes(), false)
    }

    fn add_granule(&mut self, granule: u32, allow_overflow: bool, sink: &mut Strs) -> Result<bool, Infallible> {
        self.granules_read += 1;
        for s in &self.parts[self.open].as_ref().unwrap()[granule as usize] {
            if !sink.add(s.as_bytes(), allow_overflow)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn strs(max: u32) -> Strs {
    Strs { max, ..Strs::default() }
}

#[test]
fn scan_gathers_distinct_strings_and_stops_when_too_many() {
    for (max, fits, n) in [(3, true, 3), (2, false, 2)] {
        let mut rows = Rows { parts: vec![None, Some(vec![vec!["a", "b"], vec!["a", "c"]])], ..Rows::default() };
        let mut sink = strs(max);
        assert_eq!(scan_str_dim(&mut rows, &mut sink, 0, false), Ok(fits));
        assert_eq!(sink.len(), n);
    }
}

#[test]
fn element_leaves_are_sampled_over_eight_granules() {
    let mut rows = Rows { parts: vec![Some(vec![vec!["a"]; 6]), Some(vec![vec!["b"]; 6])], ..Rows::default() };
    assert_eq!(scan_str_dim(&mut rows, &mut strs(3), 0, true), Ok(true));
    assert_eq!(rows.granules_read, 8);
}

#[test]
fn append_keeps_stored_codes_first() {
    for (stored, ok) in [(vec!["b", "a"], true), (vec!["b", "b"], false)] {
        let mut rows = Rows { parts: vec![Some(vec![vec!["a", "c"]])], stored, ..Rows::default() };
        let mut sink = strs(8);
        assert_eq!(append_dim_dicts(&mut rows, &mut sink, &[0], 2), Ok(ok));
        assert_eq!(sink.len(), if ok { 3 } else { 1 });
    }
}

#[derive(Debug, PartialEq)]
enum Cand {
    Int(u32, u32),
    Kex(u32),
    Dict(u32, u32),
}

#[derive(Default)]
struct Host {
    stats: IntStats,
    ints: Vec<i64>,
    strings: Vec<&'static str>,
    cands: Vec<Cand>,
}

impl DimInferHost for Host {
    type Error = Infallible;
    type Vec = Strs;

    fn int_stats(&mut self, _: u32) -> Result<IntStats, Infallible> {
        Ok(self.stats)
    }

    fn int_sample(&mut self, _: u32, _: u32, out: &mut Vec<i64>) -> Result<bool, Infallible> {
        out.extend(&self.ints);
        Ok(true)
    }

    fn new_vec(&mut self, max_items: u32, _: bool) -> Strs {
        strs(max_items)
    }

    fn collect(&mut self, _: u32, _: bool, vec: &mut Strs) -> Result<bool, Infallible> {
        for s in &self.strings {
            vec.add(s.as_bytes(), false)?;
        }
        Ok(true)
    }

    fn emit_int(&mut self, leaf: u32, card: u32, _: bool) {
        self.cands.push(Cand::Int(leaf, card));
    }

    fn emit_key_exists(&mut self, leaf: u32) {
        self.cands.push(Cand::Kex(leaf));
    }

    fn emit_dict(&mut self, leaf: u32, vec: &mut Strs, _: bool) -> Result<(), Infallible> {
        self.cands.push(Cand::Dict(leaf, vec.len()));
        Ok(())
    }

    fn emit_arr_flags(&mut self, _: u32, _: &mut Strs) {}
}

#[test]
fn int_cardinality_uses_range_before_sampling() {
    let stats = |nnull, range| IntStats { nrows: 10, nnull, range, nsamples: 1 };
    let cases = [
        (stats(10, None), false, None),
        (stats(10, None), true, Some(1)),
        (stats(1, Some((3, 7))), false, Some(6)),
        (stats(0, Some((0, 1_000))), false, Some(2)),
    ];
    for (stats, wide, card) in cases {
        let mut host = Host { stats, ints: vec![5, 5, 9], ..Host::default() };
        assert_eq!(int_dim_card(&mut host, 0, wide), Ok(card));
    }
}

fn text_key_col() -> DimColMeta {
    DimColMeta {
        parent: -1,
        kind: COLK_SCALAR,
        store: COLS_STR,
        col_type: COLT_TEXT,
        has_path: true,
        is_jkey: true,
        kept: true,
        present: true,
        absent: true,
        lanes: 1,
        ..DimColMeta::default()
    }
}

#[test]
fn key_presence_candidates_follow_all_others() {
    let cols = [text_key_col(), text_key_col()];
    let mut host = Host { strings: vec!["x", "y"], ..Host::default() };
    let input = DimInferInput {
        cols: &cols,
        explicit: None,
        is_table: false,
        member_leaf: -1,
        time_leaf: -1,
        dual_excl_leaf: -1,
        max_candidates: 3,
    };
    assert_eq!(infer_dim_candidates(&mut host, &input), Ok(()));
    assert_eq!(host.cands, [Cand::Dict(0, 2), Cand::Dict(1, 2), Cand::Kex(0)]);
}

#[test]
fn dimension_codes_keep_input_order_and_count_duplicates_when_full() {
    let mut strings = sift_f2_scope_store::dim_infer::DimStrings::new(3, 5);
    for value in [b"z".as_slice(), b"", b"a", b"z"] {
        assert!(strings.add(value, false).unwrap());
    }
    assert!(!strings.add(b"b", false).unwrap());
    assert!(strings.add(b"b", true).unwrap());
    assert_eq!(strings.take(), [(b"z".to_vec(), 2), (vec![], 1), (b"a".to_vec(), 1)]);
    assert!(!strings.add(b"12345", false).unwrap());
    assert!(strings.add(b"1234", false).unwrap());
}
#[test]
fn sampled_flags_skip_invalid_or_overlong_text_without_using_a_code() {
    let mut strings = sift_f2_scope_store::dim_infer::DimStrings::new(2, 0);
    for value in [&[255u8][..], &[b'a'; 64]] {
        assert!(!strings.add(value, false).unwrap());
        assert!(strings.add(value, true).unwrap());
    }
    assert!(strings.add(&[b'a'; 63], false).unwrap());
    assert_eq!(strings.take(), [(vec![b'a'; 63], 1)]);
}
