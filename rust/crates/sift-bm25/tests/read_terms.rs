mod dictionary;
mod stored;
mod written;

use dictionary::{Terms, sections, segment_of};
use sift_bm25::dict::SIFT_TERM_POS;
use sift_bm25::read::{Segment, SegmentMeta, TermInfo};
use sift_host::SiftError;
use sift_page::MemPages;
use stored::{Rng, TermSections, docmap, random_docs, store};
use written::{random_term, read_term};

fn random_terms(count: usize) -> Terms {
    let mut rng = Rng(0xD1C7);
    let term = |i| {
        let name = format!("{}{}", ["a", "same start ", "z\u{e9}"][i % 3], rng.below(1 << 40));
        let documents = [1, 2, 2, 5, 200, 1200][i % 6];
        (name.into_bytes(), random_term(i as u64, documents, 900_000, 60, [1, 20][i % 2]))
    };
    (0..count).map(term).collect()
}

fn read_all(pages: &MemPages, meta: &SegmentMeta) -> Result<Terms, SiftError> {
    let mut segment = Segment::new(pages.clone(), meta)?;
    let mut infos = Vec::new();
    let mut terms = segment.terms()?;
    while let Some((name, info)) = terms.next()? {
        infos.push((name.to_vec(), info));
    }
    let read = |(name, info): (Vec<u8>, TermInfo)| {
        let positions = info.meta.flags & SIFT_TERM_POS != 0;
        Ok((name, read_term(segment.postings(info)?, positions, 1)?))
    };
    infos.into_iter().map(read).collect()
}

const FORMATS: [u8; 3] = [1, 6, 11];

#[test]
fn every_term_comes_back_with_its_documents() {
    let docs = random_docs(&mut Rng(5), 40, 300);
    for count in [1, 32, 33, 9000] {
        let mut terms = random_terms(count);
        if count > 1000 {
            terms.values_mut().for_each(|term| *term = term.pop_first().into_iter().collect());
        }
        for format in FORMATS {
            let (pages, meta) = segment_of(&docs, &sections(&terms, format, docmap(&docs, format > 5).len()), format);
            assert!(read_all(&pages, &meta).unwrap() == terms, "{count} terms, format {format}");
            let mut segment = Segment::new(pages.clone(), &meta).unwrap();
            for (name, term) in terms.iter().step_by(count.div_ceil(300)) {
                let info = segment.term(name).unwrap().expect("a stored term is found");
                assert_eq!(info.meta.df as usize, term.len());
                assert!(read_term(segment.postings(info).unwrap(), true, 1).unwrap() == *term, "format {format}");
                let longer = [name, &b"!"[..]].concat();
                assert!(segment.term(&longer).unwrap().is_none());
            }
            assert!(segment.term(b"").unwrap().is_none());
            assert!(segment.term(b"zz").unwrap().is_none());
            drop(segment);
            assert_eq!(pages.pinned(), 0);
        }
    }
}

#[test]
fn a_segment_without_terms_finds_none() {
    let docs = random_docs(&mut Rng(5), 40, 300);
    let (pages, entry) = store(&docs, &docmap(&docs, false), 1, &[0]);
    let meta = SegmentMeta::open(pages.clone(), &entry).unwrap();
    assert!(read_all(&pages, &meta).unwrap().is_empty());
    assert!(Segment::new(pages, &meta).unwrap().term(b"a").unwrap().is_none());
}

#[test]
fn a_damaged_dictionary_never_panics() {
    let docs = random_docs(&mut Rng(5), 6, 300);
    let terms = random_terms(40);
    let mut refused = 0;
    for format in FORMATS {
        let good = sections(&terms, format, docmap(&docs, format > 5).len());
        for part in 0..2 {
            let len = [&good.dict, &good.index][part].len();
            for at in (0..len).step_by([7, 1][part]) {
                for damage in [0xFF, 0x80, 0x01] {
                    let mut bad = TermSections {
                        postings: good.postings.clone(),
                        dict: good.dict.clone(),
                        index: good.index.clone(),
                        root: good.root.clone(),
                        fst: good.fst.clone(),
                        nterms: good.nterms,
                    };
                    [&mut bad.dict, &mut bad.index][part][at] ^= damage;
                    let (pages, meta) = segment_of(&docs, &bad, format);
                    refused += u32::from(read_all(&pages, &meta).is_err());
                    let mut segment = Segment::new(pages, &meta).unwrap();
                    for name in terms.keys().step_by(9) {
                        let _ = segment.term(name);
                    }
                }
            }
        }
    }
    assert!(refused > 100, "{refused}");
}
