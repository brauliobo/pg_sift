mod stored;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::read::{Segment, SegmentMeta};
use sift_host::SiftError;
use sift_page::MemPages;
use stored::{Docs, Rng, docmap, random_docs, store};

fn read_all(pages: &MemPages, entry: &CSiftSegEntry) -> Result<Docs, SiftError> {
    let meta = SegmentMeta::open(pages.clone(), entry)?;
    let fields = meta.fields.as_ref().map_or(0, |f| f.sum_dl.len());
    let mut segment = Segment::new(pages.clone(), &meta)?;
    let (mut found, mut from, mut rank) = (Docs::new(), 0, 0);
    while let Some(mut docs) = segment.docs_from(from)? {
        assert_eq!(docs.rank_base, rank);
        let (sb, mut before) = (docs.sb, 0);
        let mask = *docs.pages();
        let rows = docs.rows().to_vec();
        let listed = (0..=255u8).filter(|p| mask[usize::from(*p) / 64] >> (p % 64) & 1 != 0);
        for (page, row) in listed.zip(rows) {
            assert_eq!(docs.docs_before(page)?, Some(before));
            before += row.iter().map(|w| w.count_ones()).sum::<u32>();
            let (block, pg) = (usize::from(page) / 16, usize::from(page) % 16);
            for column in 0..=fields {
                let lengths = if column == 0 {
                    docs.lengths(block, 1 << pg)?
                } else {
                    docs.field_lengths(column - 1, block, 1 << pg)?
                };
                let lengths = lengths.row(pg).expect("a listed page has lengths");
                for o in (0..512u16).filter(|o| row[usize::from(*o) / 64] >> (o % 64) & 1 != 0) {
                    found.entry((sb, page, o)).or_default()[column] = lengths[usize::from(o)];
                }
            }
        }
        rank += u64::from(docs.ndocs);
        from = sb + 1;
    }
    segment.release();
    Ok(found)
}

#[test]
fn every_document_and_length_comes_back() {
    let mut rng = Rng(0x9E37_79B9);
    for (round, longest) in [15, 16, 255, 256, 60_000].into_iter().cycle().take(40).enumerate() {
        let docs = random_docs(&mut rng, 300, longest);
        for (format, fields) in [(1, false), (6, true)] {
            let (pages, entry) = store(&docs, &docmap(&docs, fields), format, &[0]);
            let mut want = docs.clone();
            if !fields {
                want.values_mut().for_each(|dl| dl[1..].fill(0));
            }
            assert!(read_all(&pages, &entry).unwrap() == want, "round {round} format {format}");
            assert_eq!(pages.pinned(), 0);
        }
    }
}

#[test]
fn a_page_without_documents_has_no_lengths_and_no_number() {
    let docs = Docs::from([((2, 5, 0), [9, 1, 8]), ((3, 6, 1), [1, 1, 0]), ((7, 255, 290), [2, 0, 2])]);
    let (pages, entry) = store(&docs, &docmap(&docs, false), 1, &[0]);
    let meta = SegmentMeta::open(pages.clone(), &entry).unwrap();
    assert_eq!(meta.memory(), SegmentMeta::memory_for(3));
    let mut segment = Segment::new(pages, &meta).unwrap();
    let mut found = segment.docs_from(4).unwrap().unwrap();
    assert_eq!((found.sb, found.rank_base), (7, 2));
    assert_eq!(found.docs_before(5).unwrap(), None);
    assert!(found.lengths(0, u16::MAX).unwrap().row(5).is_none());
    assert_eq!(found.lengths(15, u16::MAX).unwrap().row(15).unwrap()[290], 2);
    assert!(found.lengths(15, 1).unwrap().row(15).is_none());
    assert!(found.field_lengths(0, 0, 1).is_err());
    assert!(segment.docs_from(8).unwrap().is_none());
}

#[test]
fn damaged_bytes_give_an_error_or_other_documents_but_never_a_panic() {
    let mut refused = 0;
    for (most, step) in [(6, 1), (3000, 1009)] {
        let docs = random_docs(&mut Rng(77), most, 300);
        for (format, fields) in [(1, false), (6, true)] {
            let good = docmap(&docs, fields);
            for at in (0..good.len()).step_by(step) {
                for damage in [0xFF, 0x80, 0x01] {
                    let mut bad = good.clone();
                    bad[at] ^= damage;
                    let (pages, entry) = store(&docs, &bad, format, &[0]);
                    refused += u32::from(read_all(&pages, &entry).is_err());
                }
            }
        }
    }
    assert!(refused > 100, "{refused}");
}
