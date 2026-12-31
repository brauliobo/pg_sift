//! Unit tests covering the safe Rust BM25 drivers (`combinator`, `dict::driver`,
//! `posting::{stream_driver,pos_driver,postw_driver}`, `facet_driver`, `walk_driver`,
//! `wbuf_asm`, `inv_driver`).

use sift_abi::SiftStatus;
use sift_bm25::bitmap::combinator::{
    CurHost, CurKind, and_seek_lim, andnot_seek_lim, cur_count, cur_est, cur_tids, or_seek_lim, pages_empty, seek_eq,
};
use sift_bm25::build_plan::ValueHost;
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::dict::driver::{
    DictIterState, DictReadHost, DictReaderState, DictWriteHost, DictWriterState, SQ_FUZZY, SQ_PREFIX, SQ_TERM,
    SQ_WILDCARD, TermMatcherState,
};
use sift_bm25::facet_driver::{FacetChunkState, merge_facet_dicts};
use sift_bm25::highlight::{HighlightSet, SeenBlocks, parse_field_weights};
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::inv_driver::{InvDriver, InvHost};
use sift_bm25::jsonb_walk::{JsonbWalkHost, walk_jsonb_slices};
use sift_bm25::planner_cost::{
    MODE_COUNT, MODE_RANKED, ScanPathCostIn, bounds_tie, compute_count_path_costs, compute_keyed_path_costs,
    compute_push_window, compute_scan_path_costs, generic_query_sel, scan_cost_docs_math, scan_workers_admit,
};
use sift_bm25::posting::postw_driver::{EmittedTermMeta, PostwDriver, PostwHost, SpoolSlot};
use sift_bm25::wbuf_asm::{PageFilter, WbufBloom, WbufPage, WbufPageHost, WbufReaderDriver, WbufTotals};
use sift_bm25::wbuf_pack::pack_sorted_doc;
use sift_bm25::wbuf_read::{SIFT_WBUF_HDR_FIELD, SIFT_WBUF_HDR_WIDE, WbufPackTerm, wbuf_pack_piece_into};
use sift_host::SiftError;

/* ---- 1. Bitmap combinator cursor tests ---- */

struct MockCur {
    kind: CurKind,
    state: i32,
    gid: u32,
    pages: [u64; 4],
    groups: Vec<(u32, [u64; 4])>,
    pos: usize,
    kids: Vec<usize>,
    est: u64,
}

struct MockCurHost {
    curs: Vec<MockCur>,
    tids: Vec<u64>,
}

impl MockCurHost {
    fn leaf(&mut self, groups: Vec<(u32, [u64; 4])>) -> usize {
        let total: u64 = groups.iter().map(|(_, p)| p.iter().map(|w| u64::from(w.count_ones())).sum::<u64>()).sum();
        let id = self.curs.len();
        self.curs.push(MockCur {
            kind: CurKind::List,
            state: 0,
            gid: 0,
            pages: [0; 4],
            groups,
            pos: 0,
            kids: Vec::new(),
            est: total,
        });
        id
    }

    fn op(&mut self, kind: CurKind, kids: Vec<usize>) -> usize {
        let id = self.curs.len();
        self.curs.push(MockCur { kind, state: 0, gid: 0, pages: [0; 4], groups: Vec::new(), pos: 0, kids, est: 0 });
        id
    }
}

impl CurHost for MockCurHost {
    type Err = ();

    fn kind(&self, id: usize) -> CurKind {
        self.curs[id].kind
    }
    fn state(&self, id: usize) -> i32 {
        self.curs[id].state
    }
    fn set_state(&mut self, id: usize, st: i32) {
        self.curs[id].state = st;
    }
    fn cur_gid(&self, id: usize) -> u32 {
        self.curs[id].gid
    }
    fn cur_pages(&self, id: usize) -> [u64; 4] {
        self.curs[id].pages
    }
    fn kids_len(&self, id: usize) -> usize {
        self.curs[id].kids.len()
    }
    fn kid(&self, id: usize, idx: usize) -> usize {
        self.curs[id].kids[idx]
    }
    fn gr_locate_and_decode(&mut self, id: usize, target: u32) -> Result<bool, ()> {
        self.leaf_seek(id, target)
    }
    fn gr_peek_gid(&mut self, id: usize, target: u32) -> Result<u32, ()> {
        Ok(if self.leaf_seek(id, target)? { self.curs[id].gid } else { u32::MAX })
    }
    fn gr_peek_pages(&mut self, _id: usize) -> Result<Option<[u64; 4]>, ()> {
        Ok(None)
    }
    fn leaf_seek(&mut self, id: usize, target: u32) -> Result<bool, ()> {
        let c = &mut self.curs[id];
        if c.state == 2 {
            return Ok(false);
        }
        if c.state == 1 && c.gid >= target {
            return Ok(true);
        }
        while c.pos < c.groups.len() && c.groups[c.pos].0 < target {
            c.pos += 1;
        }
        if c.pos >= c.groups.len() {
            c.state = 2;
            return Ok(false);
        }
        let (gid, pages) = c.groups[c.pos];
        c.gid = gid;
        c.pages = pages;
        c.state = 1;
        c.pos += 1;
        Ok(true)
    }
    fn or_has_heap(&self, _id: usize) -> bool {
        false
    }
    fn or_heapified(&self, _id: usize) -> bool {
        false
    }
    fn set_or_heapified(&mut self, _id: usize, _v: bool) {}
    fn or_hlen(&self, _id: usize) -> usize {
        0
    }
    fn set_or_hlen(&mut self, _id: usize, _n: usize) {}
    fn or_heap_build(&mut self, _id: usize) -> usize {
        0
    }
    fn or_heap_top(&self, _id: usize) -> usize {
        0
    }
    fn or_heap_sift_down(&mut self, _id: usize, _hlen: usize, _i: usize) {}
    fn or_heap_park_top(&mut self, _id: usize, _hlen: usize) {}
    fn or_merge_at(&mut self, _id: usize, _mg: u32, _hlen: usize) {}
    fn and2_into(&mut self, dst: usize, a: usize, b: usize, mask: [u64; 4]) {
        let mut p = [0u64; 4];
        for i in 0..4 {
            p[i] = self.curs[a].pages[i] & self.curs[b].pages[i] & mask[i];
        }
        self.curs[dst].gid = self.curs[a].gid;
        self.curs[dst].pages = p;
    }
    fn and2_self(&mut self, dst: usize, b: usize) {
        for i in 0..4 {
            self.curs[dst].pages[i] &= self.curs[b].pages[i];
        }
    }
    fn or2_into(&mut self, dst: usize, acc_is_dst: bool, acc_id: usize, b: usize, _slot: usize) {
        let ap = if acc_is_dst { self.curs[dst].pages } else { self.curs[acc_id].pages };
        let mut p = [0u64; 4];
        for i in 0..4 {
            p[i] = ap[i] | self.curs[b].pages[i];
        }
        self.curs[dst].gid = self.curs[b].gid;
        self.curs[dst].pages = p;
    }
    fn andnot_into(&mut self, dst: usize, a: usize, b: usize) {
        let mut p = [0u64; 4];
        for (i, slot) in p.iter_mut().enumerate() {
            *slot = self.curs[a].pages[i] & !self.curs[b].pages[i];
        }
        self.curs[dst].gid = self.curs[a].gid;
        self.curs[dst].pages = p;
    }
    fn copy_grp(&mut self, dst: usize, src: usize) {
        self.curs[dst].gid = self.curs[src].gid;
        self.curs[dst].pages = self.curs[src].pages;
    }
    fn and_count2(&self, a: usize, b: usize) -> u64 {
        (0..4).map(|i| u64::from((self.curs[a].pages[i] & self.curs[b].pages[i]).count_ones())).sum()
    }
    fn grp_count(&self, id: usize) -> u64 {
        self.curs[id].pages.iter().map(|w| u64::from(w.count_ones())).sum()
    }
    fn cur_total(&self, id: usize) -> Option<u64> {
        if self.curs[id].state == 0 && self.curs[id].kind == CurKind::List { Some(self.curs[id].est) } else { None }
    }
    fn grp_tids_append(&mut self, id: usize, _out_pos: usize) -> usize {
        let c = self.grp_count(id) as usize;
        for _ in 0..c {
            self.tids.push(u64::from(self.curs[id].gid));
        }
        c
    }
    fn gr_total(&self, id: usize) -> u64 {
        self.curs[id].est
    }
    fn ls_total(&self, id: usize) -> u64 {
        self.curs[id].est
    }
    fn op_est(&self, id: usize) -> u64 {
        self.curs[id].est
    }
}

#[test]
fn bitmap_combinators_and_or_andnot_count_tids() {
    let mut h = MockCurHost { curs: Vec::new(), tids: Vec::new() };
    let a = h.leaf(vec![(1, [0b1011, 0, 0, 0]), (3, [0b1100, 0, 0, 0])]);
    let b = h.leaf(vec![(1, [0b0010, 0, 0, 0]), (2, [0b0100, 0, 0, 0]), (3, [0b0100, 0, 0, 0])]);
    assert_eq!(cur_est(&h, a), 5);
    assert!(pages_empty([0; 4]));
    let and_c = h.op(CurKind::And, vec![a, b]);
    assert!(and_seek_lim(&mut h, and_c, 0, u32::MAX).unwrap());
    assert_eq!(h.cur_gid(and_c), 1);
    assert_eq!(h.cur_pages(and_c)[0], 0b0010);
    assert!(seek_eq(&mut h, and_c, 3).unwrap());
    assert_eq!(h.cur_pages(and_c)[0], 0b0100);
    assert!(!and_seek_lim(&mut h, and_c, 4, u32::MAX).unwrap());

    let a2 = h.leaf(vec![(1, [0b1010, 0, 0, 0]), (3, [0b0001, 0, 0, 0])]);
    let b2 = h.leaf(vec![(1, [0b0010, 0, 0, 0]), (2, [0b0100, 0, 0, 0])]);
    let or_c = h.op(CurKind::Or, vec![a2, b2]);
    assert_eq!(cur_count(&mut h, or_c).unwrap(), 4);

    let a3 = h.leaf(vec![(1, [0b1110, 0, 0, 0]), (2, [0b0001, 0, 0, 0])]);
    let b3 = h.leaf(vec![(1, [0b0100, 0, 0, 0])]);
    let an_c = h.op(CurKind::AndNot, vec![a3, b3]);
    assert!(andnot_seek_lim(&mut h, an_c, 0, u32::MAX).unwrap());
    assert_eq!(h.cur_pages(an_c)[0], 0b1010);
    assert!(or_seek_lim(&mut h, or_c, 0, u32::MAX).is_ok());

    let a4 = h.leaf(vec![(5, [0b11, 0, 0, 0])]);
    assert_eq!(cur_tids(&mut h, a4).unwrap(), 2);
}

/* ---- 2. Dictionary driver + TermMatcher round-trip ---- */

struct MemDictIo {
    dict: Vec<u8>,
    idx: Vec<u8>,
    stream: Vec<u8>,
}

impl DictWriteHost for MemDictIo {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.dict.extend_from_slice(bytes);
        Ok(())
    }
    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.idx.extend_from_slice(bytes);
        Ok(())
    }
    fn fst_add(&mut self, _term: &[u8], _block_id: u64) -> Result<(), SiftError> {
        Ok(())
    }
}

impl DictReadHost for MemDictIo {
    fn read_stream(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let s = off as usize;
        dst.copy_from_slice(&self.stream[s..s + dst.len()]);
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

#[test]
fn dict_driver_write_lookup_iter_and_matcher() {
    let mut io = MemDictIo { dict: Vec::new(), idx: Vec::new(), stream: Vec::new() };
    let mut w = DictWriterState::new(true, true, true, 0);
    let terms: Vec<String> = (0..80).map(|i| format!("term_{i:03}")).collect();
    for (i, t) in terms.iter().enumerate() {
        let meta = DecodedTermMeta {
            df: 1,
            flags: 0x02 | 0x04, // INLINE | ALL_TF1
            max_bound: (i as u8).saturating_add(1),
            inline_keys: [((i as u64 + 1) << 16) | 1, 0],
            inline_tf: [1, 0],
            ..DecodedTermMeta::default()
        };
        w.add(&mut io, t.as_bytes(), &meta, &[], u64::MAX, 65_535).unwrap();
    }
    w.flush_block(&mut io, 65_535).unwrap();

    let dict_off = 0u64;
    let dict_len = w.dict_len;
    let idx_off = dict_len;
    let idx_len = w.idx_bytes();
    let root_off = idx_off + idx_len;
    io.stream.extend_from_slice(&io.dict);
    io.stream.extend_from_slice(&io.idx);
    for &r in &w.root {
        io.stream.extend_from_slice(&r.to_le_bytes());
    }
    let stream_end = io.stream.len() as u64;
    let mut dr = DictReaderState::open(
        &mut io,
        dict_off,
        dict_len,
        idx_off,
        idx_len,
        root_off,
        w.root_count(),
        w.nterms,
        true,
        stream_end,
    )
    .unwrap();
    let found = dr.lookup(&mut io, b"term_042").unwrap().unwrap();
    assert_eq!(found.meta.max_bound, 43);
    assert!(dr.lookup(&mut io, b"term_999").unwrap().is_none());

    let mut it = DictIterState::open(&mut dr, &mut io, Some(b"term_010")).unwrap();
    let mut seen = Vec::new();
    while let Some(_e) = it
        .next_skipping::<_, fn(&[u8]) -> Result<Option<Vec<u8>>, SiftError>>(&mut dr, &mut io, Some(b"term_015"), None)
        .unwrap()
    {
        seen.push(String::from_utf8(it.term_buf[..it.term_len].to_vec()).unwrap());
    }
    assert_eq!(seen, vec!["term_010", "term_011", "term_012", "term_013", "term_014"]);

    let tm_exact = TermMatcherState::new(SQ_TERM, b"hello", 0, &[]).unwrap();
    assert_eq!(tm_exact.lo, b"hello");
    assert_eq!(tm_exact.hi.as_deref(), Some(&b"hello\0"[..]));
    let tm_pfx = TermMatcherState::new(SQ_PREFIX, b"abc", 1, &[]).unwrap();
    assert_eq!(tm_pfx.field, 0x10);
    assert_eq!(tm_pfx.strip_for_match(b"\x10abcdef"), Some(&b"abcdef"[..]));
    assert!(tm_pfx.strip_for_match(b"\x10\x1esynth").is_none());
    let tm_wc = TermMatcherState::new(SQ_WILDCARD, b"foo*bar", 0, &[]).unwrap();
    assert_eq!(tm_wc.lo, b"foo");
    let tm_fz = TermMatcherState::new(SQ_FUZZY, b"apple", 0, b"a").unwrap();
    assert!(tm_fz.skips);
    assert_eq!(tm_fz.skip_bound(b"abz", 2), Some(b"ac".to_vec()));
}

/* ---- 4. FacetChunkState + merge_facet_dicts ---- */

#[test]
fn facet_chunk_state_and_kway_merge() {
    let mut fc = FacetChunkState::default();
    let mut om = [0u64; 8];
    om[0] = 0b101; // offsets 1 and 3 on block 0
    assert!(fc.add_page(0, om, u32::MAX, 4096));
    assert_eq!(fc.recompute_total(), 2);
    assert!(fc.query_has_key(1));
    assert!(!fc.query_has_key(2));
    assert!(fc.query_has_key(3));

    let mut tids = Vec::new();
    fc.walk_tids(|blk, off| {
        tids.push((blk, off));
        Ok(())
    })
    .unwrap();
    assert_eq!(tids, vec![(0, 1), (0, 3)]);

    let mut streams: Vec<Vec<(&[u8], i64)>> =
        vec![vec![(b"apple", 2), (b"cherry", 4)], vec![(b"apple", 3), (b"banana", 5)]];
    let mut current = vec![None, None];
    let mut emitted = Vec::new();
    merge_facet_dicts(
        &mut current,
        2,
        |current, s| {
            let next = (!streams[s].is_empty()).then(|| streams[s].remove(0));
            current[s] = next.map(|(_, count)| count);
            Ok(next.map(|(term, _)| term.to_vec()))
        },
        |current, s| Ok(current[s].unwrap_or(0)),
        |t, total| {
            emitted.push((String::from_utf8(t.to_vec()).unwrap(), total));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(emitted, vec![("apple".to_owned(), 5), ("banana".to_owned(), 5), ("cherry".to_owned(), 4)]);
}

/* ---- 5. WbufReaderDriver: documents in one page and across pages, totals, page filter ---- */

/// Pages of header and records.
struct Pages {
    pages: Vec<Vec<u8>>,
    at: usize,
}

impl WbufPageHost for Pages {
    fn next_page(&mut self, filter: PageFilter<'_>, totals: &mut WbufTotals) -> Result<Option<WbufPage>, SiftError> {
        while let Some(page) = self.pages.get(self.at) {
            self.at += 1;
            let out = WbufBloom::of_page(page).is_some_and(|bloom| !filter(bloom));
            totals.add_page(page, out, true);
            if !out {
                let flags = u16::from_le_bytes([page[6], page[7]]);
                return Ok(Some(WbufPage { used: page.len() - HDR, flags, has_next: self.at < self.pages.len() }));
            }
        }
        Ok(None)
    }
    fn page_recs(&self) -> &[u8] {
        &self.pages[self.at - 1][HDR..]
    }
}

const HDR: usize = SIFT_WBUF_HDR_FIELD;

struct Piece<'a> {
    offset: u16,
    fields: &'a [u16],
    terms: &'a [WbufPackTerm<'a>],
    has_pos: bool,
    cont: bool,
}

fn page_of(pieces: &[Piece<'_>], flags: u16, ndocs: u16) -> Vec<u8> {
    let (mut page, mut bloom) = (vec![0u8; HDR], [0u64; 4]);
    let mut sum_dl = 0u32;
    for p in pieces {
        let mut rec = vec![0u8; 1024];
        let bytes = p.terms.iter().map(|t| t.term.len()).sum();
        let pos = p.terms.iter().map(|t| t.pos.len() as u32).sum();
        let dl = p.fields.iter().sum::<u16>();
        let tid = [0, 7, p.offset];
        let cont = p.cont;
        let used =
            wbuf_pack_piece_into(&mut rec, tid, dl, p.fields, cont, p.terms, bytes, p.has_pos, pos, false, &mut bloom);
        page.extend_from_slice(&rec[..used]);
        sum_dl += u32::from(dl);
        for (f, dl) in p.fields.iter().enumerate() {
            let at = SIFT_WBUF_HDR_WIDE + f * 4;
            let sum = u32::from_le_bytes(page[at..at + 4].try_into().unwrap()) + u32::from(*dl);
            page[at..at + 4].copy_from_slice(&sum.to_le_bytes());
        }
    }
    page[4..6].copy_from_slice(&ndocs.to_le_bytes());
    page[6..8].copy_from_slice(&flags.to_le_bytes());
    page[8..12].copy_from_slice(&sum_dl.to_le_bytes());
    page[16..48].copy_from_slice(&bloom.map(u64::to_le_bytes).concat());
    page[HDR - 8..HDR - 4].copy_from_slice(&u32::from(ndocs).to_le_bytes());
    page
}

fn term(hash: u32, term: &'static str, pos: &'static [u8]) -> WbufPackTerm<'static> {
    WbufPackTerm { hash, tf: 2, term: term.as_bytes(), pos }
}

#[test]
fn wbuf_reader_joins_the_pieces_of_a_document() {
    let whole = [term(1, "ab", &[4]), term(9, "cde", &[6])];
    let (first, second) = whole.split_at(1);
    let piece = |terms, cont| Piece { offset: 3, fields: &[4, 1], terms, has_pos: true, cont };
    let layouts = [
        vec![page_of(&[piece(&whole, false)], 0, 1)],
        vec![page_of(&[piece(first, false)], 0x0002, 1), page_of(&[piece(second, true)], 0, 0)],
    ];
    let mut packed = Vec::new();
    for pages in layouts {
        let mut host = Pages { pages, at: 0 };
        let mut reader = WbufReaderDriver::new(1, true);
        let doc = reader.next_doc(&mut host, &mut |_| true).unwrap().unwrap();
        assert_eq!((doc.key, doc.dl, doc.deleted, doc.has_pos), (7 << 16 | 3, 5, false, true));
        assert_eq!(doc.field_lens().collect::<Vec<_>>(), [4, 1]);
        let terms: Vec<_> = doc.terms().map(|t| (t.hash, t.tf, t.term, t.pos)).collect();
        assert_eq!(terms, [(1, 2, &b"ab"[..], &[4u8][..]), (9, 2, b"cde", &[6])]);
        let has =
            [(1, "ab"), (1, "zz"), (5, "ab"), (9, "cde"), (10, "cde")].map(|(h, t)| doc.has_term(h, t.as_bytes()));
        assert_eq!(has, [true, false, false, true, false]);
        let mut out = Vec::new();
        pack_sorted_doc(&doc, 0, true, &mut out);
        packed.push(out);
        assert!(reader.next_doc(&mut host, &mut |_| true).unwrap().is_none());
    }
    assert_eq!(packed[0], packed[1]);
}

#[test]
fn wbuf_reader_adds_the_totals_of_pages_left_out() {
    let (one, two) = ([term(0x11, "a", &[])], [term(0xFFFF, "b", &[])]);
    let piece = |terms, fields| Piece { offset: 1, fields, terms, has_pos: false, cont: false };
    let pages = vec![page_of(&[piece(&one, &[3])], 0, 1), page_of(&[piece(&two, &[5, 2])], 0, 1)];
    let mut host = Pages { pages, at: 0 };
    let mut reader = WbufReaderDriver::new(1, false);
    assert!(reader.next_doc(&mut host, &mut |bloom| bloom.has(0x11)).unwrap().unwrap().has_term(0x11, b"a"));
    assert!(reader.next_doc(&mut host, &mut |bloom| bloom.has(0x11)).unwrap().is_none());
    let t = reader.totals();
    assert_eq!((t.ndocs, t.sum_dl, t.nwalked, t.skipped_fdocs), (2, 10, 1, 1));
    assert_eq!(t.skipped_fsum[..3], [5, 2, 0]);
}

/* ---- 6. PostwDriver in-memory inline + grouped blob ---- */

struct DummyPostwHost {
    sw: Vec<u8>,
}

impl PostwHost for DummyPostwHost {
    fn blob_max(&self, _fmt64: bool) -> u64 {
        1 << 30
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn sw_tell(&self) -> u64 {
        self.sw.len() as u64
    }
    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.sw.extend_from_slice(data);
        Ok(())
    }
    fn sw_write_spool(&mut self, _slot: SpoolSlot) -> Result<(), SiftError> {
        Ok(())
    }
    fn sw_write_spool32(&mut self, _slot: SpoolSlot) -> Result<(), SiftError> {
        Ok(())
    }
    fn spool_init(&mut self, _: usize, _: usize, _: bool, _: bool, _: bool, _: usize) -> Result<(), SiftError> {
        Ok(())
    }
    fn spool_open_slot(&mut self, _: SpoolSlot) -> Result<(), SiftError> {
        Ok(())
    }
    fn spool_write(&mut self, _: SpoolSlot, _: &[u8]) -> Result<(), SiftError> {
        Ok(())
    }
    fn spool_close(&mut self, _: SpoolSlot) {}
    fn spool_finish_cleanup(&mut self) {}
    fn ks_add(&mut self, _: &[u64]) -> Result<(), SiftError> {
        Ok(())
    }
    fn ks_spilled(&self) -> bool {
        false
    }
    fn ks_spool_gate(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn ks_read_begin(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn ks_read_group(&mut self, _: &mut [u64]) -> Result<usize, SiftError> {
        Ok(0)
    }
    fn ks_encode_list(&mut self, _: bool, _: bool, _: bool) -> Result<u64, SiftError> {
        Ok(0)
    }
    fn ks_close(&mut self) {}
    fn rawfile_reset_write(&mut self, _: &[u8]) -> Result<(), SiftError> {
        Ok(())
    }
    fn rawfile_write(&mut self, _: &[u8]) -> Result<(), SiftError> {
        Ok(())
    }
    fn rawfile_stream_to_pos(&mut self, _: usize, _: u32) -> Result<usize, SiftError> {
        Ok(0)
    }
    fn rawfile_close(&mut self) {}
    fn on_header(&mut self, _: &mut EmittedTermMeta, _: Option<&[u8]>) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn read_pos_source(&mut self, _: &mut [u8]) -> Result<usize, SiftError> {
        Ok(0)
    }
}

#[test]
fn postw_driver_inline_and_list_blob() {
    let mut host = DummyPostwHost { sw: Vec::new() };
    let mut pw = PostwDriver::new(true, 1.2, 0.75, 10.0, [0.0; 14], 8192);
    pw.add(&mut host, &[(1 << 16) | 1], &[1], &[10], None, None).unwrap();
    let m1 = pw.end_term(&mut host).unwrap();
    assert_eq!(m1.df, 1);
    assert_ne!(m1.flags & 0x02, 0);

    let keys: Vec<u64> = (1..=10).map(|i| (i << 16) | 1).collect();
    let tf = vec![2u8; 10];
    let dl = vec![12u16; 10];
    pw.add(&mut host, &keys, &tf, &dl, None, None).unwrap();
    let m2 = pw.end_term(&mut host).unwrap();
    assert_eq!(m2.df, 10);
    assert!(m2.post_len > 0);
    assert_eq!(host.sw.len() as u64, m2.post_len);
}

/* ---- 7. InvDriver add + write_segment + spill_run ---- */

struct DummyInvHost {
    docs_seen: usize,
    terms_seen: Vec<String>,
    spilled_bytes: usize,
}

impl InvHost for DummyInvHost {
    fn check_reserve(&mut self, _: usize, _: usize, _: usize) -> Result<(), SiftError> {
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn segw_add_docs(
        &mut self,
        keys: &[u64],
        _: &[u16],
        _: Option<&[u16]>,
        _: Option<&[i64]>,
        _: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        self.docs_seen += keys.len();
        Ok(())
    }
    fn segw_begin_term(&mut self, term: &[u8], _: u32, _: bool) -> Result<(), SiftError> {
        self.terms_seen.push(String::from_utf8_lossy(term).into_owned());
        Ok(())
    }
    fn segw_put_postings(
        &mut self,
        _: &[u64],
        _: &[u8],
        _: &[u16],
        _: &[u8],
        _: &[u32],
        _: bool,
    ) -> Result<(), SiftError> {
        Ok(())
    }
    fn segw_end_term(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn run_sample(&mut self, _: &[u8]) -> Result<(), SiftError> {
        Ok(())
    }
    fn run_put(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.spilled_bytes += data.len();
        Ok(())
    }
}

#[test]
fn inv_driver_add_write_and_spill() {
    let mut ib = InvDriver::new(1 << 20, false, 100_000, 1 << 28, 60_000);
    let mut host = DummyInvHost { docs_seen: 0, terms_seen: Vec::new(), spilled_bytes: 0 };
    let mut t1 = [InvTermInput { term: b"beta", hash: 1, tf: 1, pos: None, r#ref: 0 }];
    ib.resolve_only(&mut t1);
    ib.add_attrs(&mut host, (1 << 16) | 1, &mut t1, 1, &[], 0, 60_000, 100_000, 1 << 30).unwrap();
    let mut t2 = [InvTermInput { term: b"alpha", hash: 2, tf: 2, pos: None, r#ref: 0 }];
    ib.resolve_only(&mut t2);
    ib.add_attrs(&mut host, (2 << 16) | 1, &mut t2, 2, &[], 0, 60_000, 100_000, 1 << 30).unwrap();
    ib.write_segment(&mut host).unwrap();
    assert_eq!(host.docs_seen, 2);
    assert_eq!(host.terms_seen, vec!["alpha", "beta"]);
    assert_eq!(ib.ndocs, 0);

    let mut t3 = [InvTermInput { term: b"gamma", hash: 3, tf: 1, pos: None, r#ref: 0 }];
    ib.resolve_only(&mut t3);
    ib.add_attrs(&mut host, (3 << 16) | 1, &mut t3, 1, &[], 0, 60_000, 100_000, 1 << 30).unwrap();
    let sm = ib.spill_run(&mut host).unwrap();
    assert_eq!(sm.ndocs, 1);
    assert!(host.spilled_bytes > 0);
}

#[test]
fn planner_cost_fallback_jsonb_and_highlight_drivers() {
    let sel = generic_query_sel(true, 100_000, 10_000_000, 20_000_000, 2);
    assert!((0.005..=0.25).contains(&sel));
    assert!((generic_query_sel(false, 0, 0, 0, 1) - 0.1).abs() < 1e-9);
    let (d, p, t) = scan_cost_docs_math(500.0, 100.0, 10_000.0, 1000.0, 200.0, 4.0, 1.0, 0.01, 0.0025);
    assert!(d >= 500.0 && p > 1.0 && t > 0.01);
    assert!(bounds_tie(100.0, 50_000.0) > 0.5);
    let nw =
        scan_workers_admit(4096.0, 500_000.0, 0.5, -1, 4, true, 5000.0, 50.0, 50_000.0, 1.0, 1000.0, MODE_RANKED, 20);
    assert_eq!(nw, 4);
    let cin = ScanPathCostIn {
        mode: MODE_RANKED,
        k: 10,
        push: false,
        nworkers: 0,
        divisor: 1.0,
        rel_pages: 1000.0,
        rel_rows: 100.0,
        idx_known: true,
        idx_cost: 200.0,
        idx_dict_cost: 10.0,
        docs: 5000.0,
        tuple_cost: 2.0,
        pass: 0.02,
        has_attr_or_semi: false,
        attr_sel: 1.0,
        fe_sel: 0.05,
        fe_cost: 20.0,
        fe_start: 0.0,
        fe_span: 1.0,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
    };
    let (rows, st, tot) = compute_scan_path_costs(&cin);
    assert_eq!(rows, 100.0);
    assert!(tot >= st && st > 0.0);
    let win = compute_push_window(&cin, 100_000.0, |docs| (docs, 2.0));
    assert!(win.is_some());
    let kc = compute_keyed_path_costs(0.1, 10, 1, 1000.0, 50.0, 500.0, 1.5, 4096.0, 0.0025, 0.01);
    assert!(kc.is_some());
    let (cs, ct) = compute_count_path_costs(
        0, 1.0, true, 100.0, 5.0, 2000.0, 2.0, 500.0, 0.9, false, 4.0, false, 1.0, 0, 1.0, 0.0025, 0.01,
    );
    assert!(ct > cs && cs > 0.0);
    assert_eq!(MODE_COUNT, 2);

    let (names, weights, joined) = parse_field_weights("title^3, body", 100.0).unwrap();
    assert_eq!(names, vec!["title", "body"]);
    assert_eq!(weights, vec![3.0, 1.0]);
    assert_eq!(joined, "title,body");
    let mut hl = HighlightSet::default();
    hl.add_exact(b"rust");
    let rendered = hl.render(b"hello rust world", &[(b"rust", 6, 10)], b"<b>", b"</b>", |_, _| false);
    assert_eq!(rendered, b"hello <b>rust</b> world");
    let mut seen = SeenBlocks::new(4096);
    let mut m1 = [0u64; 8];
    m1[0] = 0b101;
    let mut m2 = [0u64; 8];
    m2[0] = 0b010;
    assert!(!seen.merge_block(7, &m1));
    assert!(!seen.merge_block(7, &m2));
    assert!(seen.merge_block(7, &m1));

    struct MockJsonb {
        raw: Vec<u8>,
        out: Vec<u8>,
    }
    impl ValueHost for MockJsonb {
        fn check_interrupts(&mut self) -> Result<(), SiftError> {
            Ok(())
        }
        fn read_datum(&mut self, off: i32, dst: &mut [u8]) -> Result<(), SiftError> {
            let s = off as usize;
            dst.copy_from_slice(&self.raw[s..s + dst.len()]);
            Ok(())
        }
        fn write_text(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
            self.out.extend_from_slice(bytes);
            Ok(())
        }
    }
    impl JsonbWalkHost for MockJsonb {
        fn emit_numeric(&mut self, _off: i32, _len: i32) -> Result<(), SiftError> {
            self.out.extend_from_slice(b"42");
            Ok(())
        }
    }
    let mut raw = Vec::new();
    raw.extend_from_slice(&(4u32).to_ne_bytes());
    raw.extend_from_slice(&0x3000_0000u32.to_ne_bytes());
    raw.extend_from_slice(&0x2000_0000u32.to_ne_bytes());
    raw.extend_from_slice(&0x4000_0000u32.to_ne_bytes());
    raw.extend_from_slice(&2u32.to_ne_bytes());
    raw.extend_from_slice(b"hi");
    let mut jh = MockJsonb { raw, out: Vec::new() };
    walk_jsonb_slices(&mut jh).unwrap();
    assert_eq!(jh.out, b"[true, false, null, \"hi\"]");
}

#[test]
fn field_weight_errors_tell_a_bad_weight_from_a_bad_list() {
    let status = |spec| parse_field_weights(spec, 100.0).unwrap_err().status();
    for spec in ["title^0", "title^101", "title^x", "title^"] {
        assert_eq!(status(spec), SiftStatus::ErrRange, "{spec}");
    }
    for spec in ["", "name,,city", "name^3, "] {
        assert_eq!(status(spec), SiftStatus::ErrInvalidParam, "{spec}");
    }
}
