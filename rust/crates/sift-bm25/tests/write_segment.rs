use core::cell::Cell;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::encode_pos_record;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::varint::term_hash;
use sift_bm25::write::{Added, InvertedBuffer, Run, SegmentSpec, Workspace, merge_runs, shrink_runs};
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, PageBytes, PageSink};

const PAGE: usize = 8192;
const AMPLE: usize = 64 << 20;
/// Too little for the documents, for the largest term and for more than two runs at once.
const SCARCE: usize = 128 << 10;

#[derive(Default)]
struct Pages(Vec<Box<PageBytes>>);

impl PageSink for Pages {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, _min: u32) -> Result<Extent, SiftError> {
        let start = self.0.len() as u32;
        self.0.resize_with((start + want) as usize, || Box::new([0; PAGE]));
        Ok(Extent { start, nblocks: want })
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        self.0.truncate(unused.start as usize);
        Ok(())
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        Ok(Box::new([0xEE; PAGE]))
    }

    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError> {
        self.0[block.as_u32() as usize] = page;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

struct Work {
    budget: usize,
    checks: Cell<u64>,
    stop_after: u64,
}

impl Work {
    fn new(budget: usize) -> Self {
        Self { budget, checks: Cell::new(0), stop_after: u64::MAX }
    }
}

impl Workspace for Work {
    type Spool = Vec<u8>;

    fn budget(&self) -> usize {
        self.budget
    }

    fn spool(&self, _memory: usize) -> Result<Vec<u8>, SiftError> {
        Ok(Vec::new())
    }

    fn check(&self) -> Result<(), SiftError> {
        self.checks.set(self.checks.get() + 1);
        if self.checks.get() > self.stop_after { Err(SiftError::invalid("stopped")) } else { Ok(()) }
    }
}

struct Doc {
    key: u64,
    length: u32,
    terms: Vec<(Vec<u8>, u8, Vec<u8>)>,
}

/// Documents with one term in all of them, common and rare terms, and one term with very many positions.
fn docs(count: u32, positions: bool, fields: bool) -> Vec<Doc> {
    let mut state = 7_u64;
    let mut random = move |below: u64| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % below
    };
    let mut block = 0;
    (0..count)
        .map(|i| {
            // some superblocks and many rows have no document
            block += if i == count / 2 { 1000 } else { u64::from(i > 0 && i % 90 == 0) };
            let key = block << 16 | u64::from(1 + i % 90 * 3);
            let mut words = vec![(b"every".to_vec(), 1 + random(3)), (format!("only{i:05}").into_bytes(), 1)];
            words.push((format!("common{}", random(20)).into_bytes(), 1 + random(40)));
            words.push((format!("rare{}", random(3000)).into_bytes(), 1));
            if fields {
                words.push((vec![0x10 + random(2) as u8, b'x'], 1 + random(5)));
            }
            if i == count / 3 {
                words.push((b"long".to_vec(), 400_000));
            }
            let length = words.iter().map(|&(_, tf)| tf as u32).sum();
            let terms = words.into_iter().map(|(term, tf)| {
                let mut at = 0;
                let places: Vec<u32> = (0..tf).map(|_| (at += 1 + random(200) as u32, at).1).collect();
                (term, tf.min(255) as u8, if positions { encode_pos_record(&places) } else { Vec::new() })
            });
            Doc { key, length, terms: terms.collect() }
        })
        .collect()
}

fn write(docs: &[Doc], spec: SegmentSpec, work: &Work) -> Result<(usize, CSiftSegEntry, Pages), SiftError> {
    let mut buffer = InvertedBuffer::new(&spec, work.budget)?;
    let mut runs: Vec<Run<Vec<u8>>> = Vec::new();
    for doc in docs {
        let mut terms: Vec<_> = doc
            .terms
            .iter()
            .map(|(term, tf, record)| InvTermInput {
                term,
                hash: term_hash(term),
                tf: *tf,
                pos: spec.positions.then_some(record),
                r#ref: 0,
            })
            .collect();
        terms.sort_by_key(|term| (term.hash, term.term));
        if buffer.add(doc.key, &mut terms, doc.length)? == Added::Full {
            runs.push(buffer.spill(work)?);
            assert!(buffer.is_empty());
            assert_eq!(buffer.add(doc.key, &mut terms, doc.length)?, Added::Yes);
        }
    }
    let count = runs.len();
    let (entry, pages) = if runs.is_empty() {
        buffer.write(Pages::default(), spec, work)?
    } else {
        runs.push(buffer.spill(work)?);
        merge_runs(runs, Pages::default(), spec, work)?
    };
    Ok((count, entry, pages))
}

fn spec(format: u8, positions: bool, fields: usize) -> SegmentSpec {
    SegmentSpec { generation: 9, format, positions, k1: 1.2, b: 0.75, fields }
}

#[test]
fn a_segment_has_the_same_bytes_whatever_the_budget() {
    for (formats, fields) in [(&[1, 2, 3, 4, 5, 10, 11][..], 0), (&[6, 7, 8, 9, 10, 11], 2)] {
        for positions in [false, true] {
            let docs = docs(20_000, positions, fields > 0);
            for &format in formats {
                let spec = spec(format, positions, fields);
                let (runs, entry, pages) = write(&docs, spec, &Work::new(AMPLE)).expect("written");
                assert_eq!((runs, entry.ndocs), (0, 20_000));
                let scarce = Work::new(SCARCE);
                let (runs, other, others) = write(&docs, spec, &scarce).expect("written");
                assert!(runs > 4, "{runs} runs");
                assert_eq!(format!("{entry:?}"), format!("{other:?}"));
                let differ = pages.0.iter().zip(&others.0).position(|(a, b)| a != b);
                assert_eq!((differ, pages.0.len()), (None, others.0.len()), "format {format}, positions {positions}");
            }
        }
    }
}

#[test]
fn the_caller_can_stop_a_write_at_each_page_of_documents_and_each_term() {
    let docs = docs(9_000, true, false);
    let work = Work::new(AMPLE);
    write(&docs, spec(1, true, 0), &work).expect("written");
    assert!(work.checks.get() >= 100 + 9_000 + 2_000, "{} checks", work.checks.get());
    for stop_after in [0, 50, 200, 9_000] {
        let work = Work { stop_after, ..Work::new(AMPLE) };
        assert!(write(&docs, spec(1, true, 0), &work).is_err_and(|why| why.to_string().contains("stopped")));
    }
}

#[test]
fn shrinking_keeps_the_documents() {
    let docs = docs(3_000, true, false);
    let work = Work::new(SCARCE);
    let spec = spec(4, true, 0);
    let mut buffer = InvertedBuffer::new(&spec, AMPLE).expect("made");
    let runs: Vec<_> = docs
        .chunks(200)
        .map(|part| {
            for doc in part {
                let mut terms = [InvTermInput { term: b"a", hash: term_hash(b"a"), tf: 1, pos: Some(&[2]), r#ref: 0 }];
                assert_eq!(buffer.add(doc.key, &mut terms, 1).expect("added"), Added::Yes);
            }
            buffer.spill(&work).expect("spilled")
        })
        .collect();
    let left = shrink_runs(runs, 3, &work).expect("merged");
    assert_eq!((left.len(), left.iter().map(|run| run.info.docs).sum::<u64>()), (3, 3_000));
}
