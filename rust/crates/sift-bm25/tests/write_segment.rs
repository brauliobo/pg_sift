mod pages;

use pages::{Dead, Pages, Work};
use pages::{UNREADABLE, stored_value};
use sift_abi::bytes::{u32_at, u64_at};
use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::encode_pos_record;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::read::SegmentMeta;
use sift_bm25::segment::attributes::{AttributeLayout, AttributeState};
use sift_bm25::segment::header::SegmentHeader;
use sift_bm25::varint::term_hash;
use sift_bm25::write::{Added, InvertedBuffer, Run, SegmentSpec, WriteLimits, merge_runs, shrink_runs};
use sift_host::SiftError;
use sift_page::page::{SIFT_PAGE_PAYLOAD, page_used};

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
    write_with(docs, spec, false, work)
}

fn write_with(
    docs: &[Doc],
    spec: SegmentSpec,
    captured: bool,
    work: &Work,
) -> Result<(usize, CSiftSegEntry, Pages), SiftError> {
    let mut buffer = InvertedBuffer::new(&spec, work.budget)?;
    if captured {
        buffer = buffer.with_attributes(spec.attributes)?;
    }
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
        let of_row: Vec<_> = (0..if captured { spec.attributes.columns() } else { 0 })
            .map(|column| stored_value(doc.key, column))
            .collect();
        let values: Vec<_> = of_row.iter().map(|&(value, _)| value).collect();
        let nulls =
            of_row.iter().rev().fold(0, |bits, &(_, state)| bits << 1 | u8::from(state == AttributeState::Null));
        if buffer.add_with_attributes(doc.key, &mut terms, doc.length, &values, nulls)? == Added::Full {
            runs.push(buffer.spill(work)?);
            assert!(buffer.is_empty());
            assert_eq!(buffer.add_with_attributes(doc.key, &mut terms, doc.length, &values, nulls)?, Added::Yes);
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
    SegmentSpec {
        superblock: sift_bm25::write::SuperblockSize::<{ sift_bm25::SIFT_SB_SHIFT }>,
        generation: 9,
        format,
        positions,
        k1: 1.2,
        b: 0.75,
        fields,
        attributes: AttributeLayout::default(),
        limits: WriteLimits::for_format(format),
    }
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
            let last = docs.last().unwrap().key >> pages::KEY_SHIFT;
            let is_dead = |doc: &Doc| doc.key % 7 == 0 || doc.key >> pages::KEY_SHIFT == last;
            let mut dead = Dead(docs.iter().filter(|doc| is_dead(doc)).map(|doc| doc.key).collect());
            let live: Vec<Doc> = docs.iter().filter(|doc| !is_dead(doc)).cloned().collect();
            assert!(docs.iter().any(|doc| doc.key >> pages::KEY_SHIFT == last) && live.len() > 8_000);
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
        let at = rows + 40;
        let page = meta.header.live_first as usize + at / SIFT_PAGE_PAYLOAD;
        pages.0[page][SIFT_PAGE_DATA_OFFSET + at % SIFT_PAGE_PAYLOAD] &= !1;
        assert!(verify_segment(&pages, &entry, 1.2, 0.75, false).is_err());
        entry.flags |= sift_bm25::abi_consts::SIFT_SEG_DIRTY;
        assert_eq!(verify_segment(&pages, &entry, 1.2, 0.75, false).expect("one deletion").live_docs, 11999);
    }
}

/// The bytes of a segment that hold its documents, and where they end.
fn document_bytes(entry: &CSiftSegEntry, pages: &Pages) -> Vec<u8> {
    let page = &pages.0[entry.header_blk as usize];
    let header = SegmentHeader::decode(entry.header_blk, &page[24..24 + page_used(&page[..])]).expect("a header");
    let blocks = header.extents.iter().flat_map(|extent| extent.start..extent.start + extent.nblocks);
    let mut bytes: Vec<u8> =
        blocks.flat_map(|block| pages.0[block as usize][24..24 + SIFT_PAGE_PAYLOAD].to_vec()).collect();
    bytes.truncate(header.docmap.len as usize);
    bytes
}

/// The number of `width` bits at bit `at`.
fn bits(bytes: &[u8], at: usize, width: usize) -> u64 {
    (0..width).map(|bit| u64::from(bytes[(at + bit) / 8] >> ((at + bit) % 8) & 1) << bit).sum()
}

/// Reads a stored column without the code that wrote it.
fn stored_column(bytes: &[u8], docs: &[Doc], columns: usize, column: usize) -> Vec<(i64, AttributeState)> {
    let end = bytes.len();
    let superblocks = u32_at(bytes, end - 4) as usize;
    let fields = if u32_at(bytes, end - 8) & 1 << 30 == 0 { 0 } else { 16 * 2 * superblocks + 16 + 16 * 16 };
    assert_eq!(u32_at(bytes, end - 8) & !(1 << 30), 1 << 31 | columns as u32);
    let directory = end - 16 - fields - superblocks * columns * 40;
    let mut found = Vec::new();
    for (number, of_block) in docs.chunk_by(|a, b| a.key >> pages::KEY_SHIFT == b.key >> pages::KEY_SHIFT).enumerate() {
        let entry = &bytes[directory + (number * columns + column) * 40..][..40];
        let record = &bytes[u64_at(entry, 0) as usize..][..u32_at(entry, 8) as usize];
        assert_eq!(record[..24], entry[16..], "the directory repeats the head of the record");
        let (base, unknown, width, flags) = (u64_at(record, 0), u64_at(record, 8), record[20] as usize, record[21]);
        assert_eq!(flags & 1 != 0, record.len() == 24);
        let mut start = 24;
        for page in of_block.chunk_by(|a, b| a.key >> 16 == b.key >> 16) {
            let rows = page.last().map_or(0, |doc| doc.key & 0xffff) as usize;
            for doc in page {
                let row = (doc.key & 0xffff) as usize - 1;
                found.push(match width {
                    0 => (0, AttributeState::Unknown),
                    64 if record[start + rows * 8 + row] == 0 => {
                        (u64_at(record, start + row * 8) as i64, AttributeState::Value)
                    }
                    64 => (0, AttributeState::Unknown),
                    _ => match bits(&record[start..], row * width, width) {
                        0 => (0, AttributeState::Null),
                        code if code == unknown => (0, AttributeState::Unknown),
                        code => (base.wrapping_add(code - 1) as i64, AttributeState::Value),
                    },
                });
            }
            start += (rows * width).div_ceil(8) + if width == 64 { rows } else { 0 };
        }
        assert_eq!(start.max(24), record.len());
    }
    found
}

#[test]
fn stored_columns_are_the_same_whether_captured_or_read_from_the_table() {
    let layout = AttributeLayout::new(3, 0b101).expect("a layout");
    for fields in [0, 2] {
        let docs = docs(20_000, false, fields > 0);
        let spec = SegmentSpec { attributes: layout, ..spec(11, false, fields) };
        let (runs, _, pages) = write_with(&docs, spec, true, &Work::new(AMPLE)).expect("written");
        assert_eq!(runs, 0);
        for (captured, budget) in [(true, SCARCE), (false, AMPLE), (false, SCARCE)] {
            let (_, _, others) = write_with(&docs, spec, captured, &Work::new(budget)).expect("written");
            assert!(pages.0 == others.0, "captured {captured}, budget {budget}, {fields} fields");
        }
        let unreadable = Work { unreadable: true, ..Work::new(SCARCE) };
        let (_, entry, pages) = write_with(&docs, spec, false, &unreadable).expect("written");
        let bytes = document_bytes(&entry, &pages);
        for column in 0..3 {
            let expected = docs.iter().map(|doc| match doc.key % UNREADABLE {
                0 => (0, AttributeState::Unknown),
                _ => stored_value(doc.key, column),
            });
            assert!(stored_column(&bytes, &docs, 3, column).into_iter().eq(expected), "column {column}");
        }
    }
}

#[test]
fn sorted_build_runs_preserve_the_eighth_null_bit_and_term_order() -> Result<(), SiftError> {
    use sift_abi::varint::{get_varint_upto, put_varint, zigzag};
    use sift_bm25::write::{RunInfo, RunInput, write_sorted_runs};

    struct Input<'a>(&'a [u8]);
    impl RunInput for Input<'_> {
        fn byte(&mut self) -> Result<u8, SiftError> {
            let (&b, tail) = self.0.split_first().expect("run byte");
            self.0 = tail;
            Ok(b)
        }

        fn number(&mut self) -> Result<u64, SiftError> {
            let (n, len) = get_varint_upto(self.0, 64).expect("run number");
            self.0 = &self.0[len..];
            Ok(n)
        }
    }

    let attributes = AttributeLayout::new(8, 0x80)?;
    let spec = SegmentSpec { attributes, ..spec(11, false, 0) };
    let work = Work::new(AMPLE);
    let mut buffer = InvertedBuffer::new(&spec, AMPLE)?.with_attributes(attributes)?;
    let mut streams = Vec::new();
    for (key, nulls) in [(1, 0x80), (2, 0)] {
        let mut values = [0; 8];
        values[7] = -42;
        let mut term = [InvTermInput { term: b"word", hash: term_hash(b"word"), tf: 1, pos: None, r#ref: 0 }];
        assert_eq!(buffer.add_with_attributes(key, &mut term, 1, &values, nulls)?, Added::Yes);
        let mut stream = Vec::new();
        for n in [key, 1, u64::from(nulls)] {
            put_varint(&mut stream, n);
        }
        if nulls == 0 {
            put_varint(&mut stream, zigzag(values[7]));
        }
        sift_bm25::runs::encode_dump_term(b"word", 1, false, &mut stream);
        sift_bm25::runs::encode_dump_postings(&mut 0, &[key], &[1], &[1], None, &[], &mut stream);
        put_varint(&mut stream, 0);
        streams.push(stream);
    }
    let info = RunInfo { docs: 1, fields: 0, attributes };
    let runs = streams.iter().rev().map(|s| Run { info, bytes: Input(s) }).collect();
    let (expected, pages) = buffer.write(Pages::default(), spec, &work)?;
    let (actual, merged) = write_sorted_runs(runs, Pages::default(), spec, &work)?;
    assert_eq!(format!("{expected:?}"), format!("{actual:?}"));
    assert!(pages.0 == merged.0);
    Ok(())
}

#[test]
fn write_limits_control_dict_blocks_and_grouped_threshold() -> Result<(), SiftError> {
    let input = docs(512, false, false);
    let small_block = SegmentSpec {
        limits: WriteLimits { dict_block_bytes: 16, ..WriteLimits::for_format(11) },
        ..spec(11, false, 0)
    };
    let err = write(&input, small_block, &Work::new(AMPLE)).unwrap_err();
    assert!(format!("{err:?}").contains("dictionary block"), "unexpected error: {err:?}");

    let low_grouped =
        SegmentSpec { limits: WriteLimits { grouped_min_df: 10, ..WriteLimits::for_format(11) }, ..spec(11, false, 0) };
    let (_, entry, pages) = write(&input, low_grouped, &Work::new(AMPLE))?;
    let result = sift_bm25::read::verify_segment(&pages, &entry, 1.2, 0.75, false)?;
    assert!(result.parts.grouped_dir > 0);
    Ok(())
}

#[test]
fn docmap_round_trips_at_superblock_boundaries() -> Result<(), SiftError> {
    let width = if cfg!(feature = "sb-shift-3") { 8 } else { 256 };
    let docs: Vec<_> = (0..2 * width + 1)
        .flat_map(|page| {
            [1, 291].map(|offset| Doc {
                key: page << 16 | offset,
                length: 1,
                terms: vec![(b"word".to_vec(), 1, vec![])],
            })
        })
        .collect();
    for grouped_min_df in [1, u32::MAX] {
        let mut spec = spec(11, false, 0);
        spec.limits.grouped_min_df = grouped_min_df;
        let (_, entry, pages) = write(&docs, spec, &Work::new(AMPLE))?;
        let result = sift_bm25::read::verify_segment(&pages, &entry, 1.2, 0.75, false)?;
        assert_eq!(result.parts.grouped_dir > 0, grouped_min_df == 1);
        let meta = SegmentMeta::open(&pages, &entry)?;
        let mut segment = sift_bm25::read::Segment::new(&pages, &meta)?;
        let term = segment.term(b"word")?.expect("term");
        let mut postings = segment.postings(term)?;
        let mut start = 0;
        for (sb, count) in [width, width, 1].into_iter().enumerate() {
            let group = postings.seek(sb as u32)?.expect("posting group");
            let rows = group.documents();
            assert_eq!(rows.sb, sb as u32);
            let end = start + 2 * count as usize;
            assert!(rows.keys().eq(docs[start..end].iter().map(|d| d.key)));
            start = end;
            let chunk = segment.docs_from(sb as u32)?.expect("DOCMAP superblock");
            assert_eq!(chunk.sb, sb as u32);
            assert_eq!(chunk.rows().len(), count as usize);
            assert_eq!(u64::from(chunk.ndocs), 2 * count);
            for row in chunk.rows() {
                assert_eq!((row[0], row[290 / 64]), (1, 1 << (290 % 64)));
            }
        }
        assert!(segment.docs_from(3)?.is_none());
        assert!(postings.seek(3)?.is_none());
    }
    Ok(())
}

#[test]
fn docmap_checks_page_numbers_even_for_a_single_row() {
    use sift_bm25::bitmap::{ContainerType, chunk::chunk_encode};
    use sift_bm25::segment::masks::docmap_pages;
    for encoding in [ContainerType::Array, ContainerType::Bitmap] {
        let chunk = chunk_encode(&[1 << 8, 0, 0, 0], &[1, 0, 0, 0, 0, 0, 0, 0], encoding);
        assert_eq!(docmap_pages(&chunk).is_err(), cfg!(feature = "sb-shift-3"));
    }
}
