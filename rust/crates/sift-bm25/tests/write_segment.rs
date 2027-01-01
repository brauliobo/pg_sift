mod pages;

use pages::{Dead, Pages, Work};
use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::encode_pos_record;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::read::SegmentMeta;
use sift_bm25::varint::term_hash;
use sift_bm25::write::{Added, InvertedBuffer, Run, SegmentSpec, merge_runs, shrink_runs};
use sift_host::SiftError;

const AMPLE: usize = 64 << 20;
/// Too little for the documents, for the largest term and for more than two runs at once.
const SCARCE: usize = 128 << 10;

#[derive(Clone)]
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
            block += if i == count / 2 || i == count / 10 * 9 { 1000 } else { u64::from(i > 0 && i % 90 == 0) };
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

#[test]
fn merged_segments_have_the_bytes_of_one_written_from_the_documents_that_live() {
    for (format, fields) in [(1, 0), (4, 0), (6, 2), (9, 2), (11, 0), (11, 2)] {
        for positions in [false, true] {
            let docs = docs(12_000, positions, fields > 0);
            let spec = spec(format, positions, fields);
            // every other document is in the second segment, and a whole superblock is dead
            let is_dead = |doc: &Doc| doc.key % 7 == 0 || doc.key >> 24 == 8;
            let mut dead = Dead(docs.iter().filter(|doc| is_dead(doc)).map(|doc| doc.key).collect());
            let live: Vec<Doc> = docs.iter().filter(|doc| !is_dead(doc)).cloned().collect();
            assert!(docs.iter().any(|doc| doc.key >> 24 == 8) && live.len() > 8_000);
            let (_, expected, pages) = write(&live, spec, &Work::new(AMPLE)).expect("written");
            for budget in [AMPLE, SCARCE] {
                let work = Work::new(budget);
                let runs = [0, 1].map(|half| {
                    let part: Vec<Doc> = docs.iter().skip(half).step_by(2).cloned().collect();
                    let (_, entry, stored) = write(&part, spec, &Work::new(AMPLE)).expect("written");
                    let meta = SegmentMeta::open(&stored, &entry).expect("opened");
                    Run::from_segment(&stored, &meta, fields, &mut dead, &work).expect("read").expect("some live")
                });
                let (entry, merged) = merge_runs(runs.into(), Pages::default(), spec, &work).expect("merged");
                assert_eq!(format!("{entry:?}"), format!("{expected:?}"));
                assert!(merged.0 == pages.0, "format {format}, positions {positions}, budget {budget}");
            }
        }
    }
}

#[test]
fn a_segment_without_live_documents_gives_no_run() {
    let docs = docs(500, true, false);
    let work = Work::new(AMPLE);
    let (_, entry, stored) = write(&docs, spec(1, true, 0), &work).expect("written");
    let meta = SegmentMeta::open(&stored, &entry).expect("opened");
    let mut dead = Dead(docs.iter().map(|doc| doc.key).collect());
    assert!(Run::from_segment(&stored, &meta, 0, &mut dead, &work).expect("read").is_none());
}

#[test]
fn field_lengths_predate_the_live_field_totals() {
    use sift_bm25::read::{Liveness, StoredLiveness};
    for format in 6..=9 {
        let (_, mut entry, pages) =
            write(&docs(8, false, true), spec(format, false, 2), &Work::new(AMPLE)).expect("write");
        entry.flags |= sift_bm25::abi_consts::SIFT_SEG_DIRTY;
        let meta = SegmentMeta::open(&pages, &entry).expect("metadata");
        let mut live = StoredLiveness::new(&pages, &meta, &entry).expect("live rows");
        assert_eq!(live.dead_docs().expect("count"), 0);
    }
}

#[test]
fn verifying_walk_checks_the_manifest_and_reads_all_postings() {
    use sift_bm25::read::verify_segment;
    for (format, fields) in
        [(1, 0), (2, 0), (3, 0), (4, 0), (6, 2), (7, 2), (8, 2), (9, 2), (10, 0), (11, 0), (10, 2), (11, 2)]
    {
        for positions in [false, true] {
            let mut input = docs(420, positions, fields != 0);
            for doc in &mut input {
                if positions && fields == 0 {
                    for (_, tf, record) in &mut doc.terms {
                        *record = encode_pos_record(&(0..u32::from(*tf)).collect::<Vec<_>>());
                    }
                }
            }
            let (_, mut entry, pages) =
                write(&input, spec(format, positions, fields), &Work::new(AMPLE)).expect("write");
            let stats = verify_segment(&pages, &entry, 1.2, 0.75, false)
                .unwrap_or_else(|e| panic!("format {format} positions {positions}: {e:?}"));
            assert_eq!(stats.live_docs, input.len() as u64);
            assert_eq!(stats.postings, input.iter().map(|d| d.terms.len() as u64).sum::<u64>());
            entry.ndocs += 1;
            let error = verify_segment(&pages, &entry, 1.2, 0.75, false).unwrap_err();
            assert!(format!("{error:?}").contains("Header (gen 9, 420 docs, SBs"));
        }
    }
}

#[test]
fn verifying_walk_rejects_bad_positions_bounds_and_field_totals() {
    use sift_bm25::read::verify_segment;
    use sift_page::page::SIFT_PAGE_DATA_OFFSET;
    let doc = Doc { key: 1, length: 1, terms: vec![(b"needle".to_vec(), 1, encode_pos_record(&[0]))] };
    let (_, entry, mut pages) = write(&[doc], spec(11, true, 0), &Work::new(AMPLE)).expect("write");
    verify_segment(&pages, &entry, 1.2, 0.75, false).expect("valid inline posting");
    let meta = SegmentMeta::open(&pages, &entry).expect("open");
    let page = meta.header.extents[0].start as usize;
    let dict = SIFT_PAGE_DATA_OFFSET + meta.header.dict.off as usize;
    let after = dict + pages.0[page][dict..].windows(6).position(|w| w == b"needle").expect("term") + 6;
    // Packed entry after the term: flags/df, bound, key, record length, record.
    for (offset, byte, message) in [(1, 0, "score bounds"), (4, encode_pos_record(&[1])[0], "positions")] {
        let saved = pages.0[page][after + offset];
        pages.0[page][after + offset] = byte;
        let error = verify_segment(&pages, &entry, 1.2, 0.75, false).unwrap_err();
        assert!(error.to_string().contains(message), "{error:?}");
        pages.0[page][after + offset] = saved;
    }
    let (_, entry, mut pages) = write(&docs(8, false, true), spec(11, false, 2), &Work::new(AMPLE)).expect("write");
    let meta = SegmentMeta::open(&pages, &entry).expect("open");
    let map = meta.header.docmap;
    let page = meta.header.extents[0].start as usize;
    let trailer = SIFT_PAGE_DATA_OFFSET + (map.off + map.len) as usize
        - 16
        - 16 * sift_bm25::seg_abi_consts::SIFT_MAX_BM25_FIELDS;
    pages.0[page][trailer] ^= 1;
    let error = verify_segment(&pages, &entry, 1.2, 0.75, false).unwrap_err();
    assert!(error.to_string().contains("Field totals"), "{error:?}");
}

#[test]
fn verifying_walk_checks_seeks_and_counts_live_documents() {
    use sift_bm25::read::verify_segment;
    use sift_page::page::SIFT_PAGE_DATA_OFFSET;
    for sparse in [false, true] {
        let input: Vec<_> = (0..12_000u64)
            .map(|i| {
                let key =
                    if sparse { (i * 4) << 16 | 1 } else { (i / 1000) << 24 | (i % 1000 / 100) << 16 | (i % 100 + 1) };
                let freq = (i % 29 + 1) as u8;
                Doc { key, length: freq.into(), terms: vec![(b"word".to_vec(), freq, vec![])] }
            })
            .collect();
        let (_, mut entry, mut pages) = write(&input, spec(11, false, 0), &Work::new(AMPLE)).expect("write");
        let result = verify_segment(&pages, &entry, 1.2, 0.75, false).expect("verify seeks");
        assert_eq!(result.live_docs, 12000);
        if sparse {
            assert!(result.parts.list_codec > 0);
        } else {
            assert!(result.parts.grouped_dir > 0);
        }
        let meta = SegmentMeta::open(&pages, &entry).expect("open");
        let live = &mut pages.0[meta.header.live_first as usize][SIFT_PAGE_DATA_OFFSET..];
        let rows = sift_abi::bytes::u64_at(live, 32) as usize;
        live[4] = 1;
        live[8] = 1;
        live[48] = 1;
        live[rows + 40] &= !1;
        assert!(verify_segment(&pages, &entry, 1.2, 0.75, false).is_err());
        entry.flags |= sift_bm25::abi_consts::SIFT_SEG_DIRTY;
        assert_eq!(verify_segment(&pages, &entry, 1.2, 0.75, false).expect("one deletion").live_docs, 11999);
    }
}
