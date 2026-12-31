mod dictionary;
mod stored;
#[allow(dead_code, reason = "the stream reads the terms itself")]
mod written;

use std::collections::BTreeSet;

use dictionary::{Terms, sections, segment_of};
use sift_bm25::SIFT_FIELD_BASE;
use sift_bm25::read::{Liveness, SegmentMeta, SegmentSink, stream};
use sift_bm25::segment::batch::{DocBatch, PostingBatch};
use sift_bm25::segment::masks::{OffsetMask, PageMask};
use sift_host::SiftError;
use sift_page::MemPages;
use stored::{Docs, FIELDS, Rng, docmap, random_docs, store};
use written::{Term, position_records};

type Doc = (u32, u8, u16);

struct Dead(BTreeSet<Doc>);

impl Liveness for Dead {
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError> {
        Ok(self.0.range((sb, 0, 0)..(sb + 1, 0, 0)).next().is_none())
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        let listed = (0..=255u8).filter(|p| pages[usize::from(*p) / 64] >> (p % 64) & 1 != 0);
        for (page, row) in listed.zip(rows) {
            for &(_, _, o) in self.0.range((sb, page, 0)..=(sb, page, u16::MAX)) {
                row[usize::from(o) / 64] &= !(1 << (o % 64));
            }
        }
        Ok(())
    }

    fn dead_docs(&mut self) -> Result<u64, SiftError> {
        Ok(self.0.len() as u64)
    }
}

/// What a stream gives, with its batches put together.
#[derive(Debug, Default, PartialEq)]
struct Streamed {
    docs: Vec<(u64, u16, Vec<u16>)>,
    terms: Vec<(Vec<u8>, u32, Vec<(u64, u8, u16, Vec<u8>)>)>,
}

impl SegmentSink for Streamed {
    fn docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError> {
        assert_eq!(docs.keys.len(), docs.lengths.len());
        let fields = docs.field_lengths.len() / docs.keys.len();
        for (i, (&key, &length)) in docs.keys.iter().zip(docs.lengths).enumerate() {
            self.docs.push((key, length, docs.field_lengths[i * fields..][..fields].to_vec()));
        }
        Ok(())
    }

    fn term(&mut self, term: &[u8], documents: u32) -> Result<(), SiftError> {
        self.terms.push((term.to_vec(), documents, Vec::new()));
        Ok(())
    }

    fn postings(&mut self, postings: &PostingBatch<'_>) -> Result<(), SiftError> {
        let positions = postings.positions.expect("every term here has positions");
        let mut records = positions.records;
        for (i, &key) in postings.keys.iter().enumerate() {
            let (record, rest) = records.split_at(positions.lengths[i] as usize);
            records = rest;
            let found = (key, postings.tf[i], postings.lengths[i], record.to_vec());
            self.terms.last_mut().expect("a term comes before its postings").2.push(found);
        }
        assert!(records.is_empty());
        Ok(())
    }
}

const fn key_of((sb, page, offset): Doc) -> u64 {
    ((sb as u64) << 8 | page as u64) << 16 | (offset as u64 + 1)
}

const fn doc_of(key: u64) -> Doc {
    ((key >> 24) as u32, (key >> 16) as u8, key as u16 - 1)
}

/// Terms over documents of the segment, some of them of a field.
fn terms_of(docs: &Docs, rng: &mut Rng) -> Terms {
    let candidates = docs.keys().map(|&doc| key_of(doc)).collect::<Vec<_>>();
    let shares = [1, 2, 7, 40, 1000];
    let mut term = |i: u64| {
        let share = shares[i as usize % shares.len()];
        let mut documents = Term::new();
        for &key in &candidates {
            if rng.below(share) != 0 {
                continue;
            }
            let first = rng.below(900) as u32;
            let positions = (0..=rng.below(5) as u32).map(|n| first + n * 3).collect();
            documents.insert(key, (rng.below(30) as u8 + 1, positions));
        }
        let field = SIFT_FIELD_BASE + (i % 3) as u8;
        let name = if i % 3 < FIELDS as u64 { format!("{}w{i}", char::from(field)) } else { format!("word{i}") };
        (name.into_bytes(), documents)
    };
    (0..30).map(&mut term).filter(|(_, documents)| !documents.is_empty()).collect()
}

fn expected(docs: &Docs, terms: &Terms, dead: &Dead, fields: bool) -> Streamed {
    let lives = |doc: &Doc| !dead.0.contains(doc);
    let listed = docs.iter().filter(|(doc, _)| lives(doc));
    let listed = listed.map(|(&doc, dl)| (key_of(doc), dl[0], if fields { dl[1..].to_vec() } else { Vec::new() }));
    let term = |(name, term): (&Vec<u8>, &Term)| {
        let column = usize::from(name[0].wrapping_sub(SIFT_FIELD_BASE)) + 1;
        let column = if fields && column <= FIELDS { column } else { 0 };
        let (mut records, lengths) = position_records(term);
        let mut found = Vec::new();
        for ((&key, &(frequency, _)), length) in term.iter().zip(lengths) {
            let rest = records.split_off(length as usize);
            let record = std::mem::replace(&mut records, rest);
            if lives(&doc_of(key)) {
                found.push((key, frequency, docs[&doc_of(key)][column], record));
            }
        }
        (!found.is_empty()).then(|| (name.clone(), found.len() as u32, found))
    };
    Streamed { docs: listed.collect(), terms: terms.iter().filter_map(term).collect() }
}

fn streamed(pages: &MemPages, meta: &SegmentMeta, dead: &mut Dead, budget: usize) -> Result<Streamed, SiftError> {
    let mut found = Streamed::default();
    let fields = meta.fields.as_ref().map_or(0, |fields| fields.sum_dl.len());
    stream(pages.clone(), meta, fields, dead, budget, &mut found)?;
    Ok(found)
}

fn random_segment(rng: &mut Rng, most: u64) -> (Docs, Terms) {
    let mut docs = random_docs(rng, most, 900);
    docs.values_mut().for_each(|dl| dl[0] = dl[0].max(1));
    let terms = terms_of(&docs, rng);
    (docs, terms)
}

const FORMATS: [u8; 3] = [1, 6, 11];

#[test]
fn live_documents_and_terms_come_back_at_any_budget() {
    let mut rng = Rng(0x57E4);
    for most in [3, 400, 9000] {
        let (docs, terms) = random_segment(&mut rng, most);
        for kill in [0, 2, 1] {
            let mut dead = Dead(docs.keys().copied().filter(|_| kill > 0 && rng.below(kill) == 0).collect());
            for format in FORMATS {
                let start = docmap(&docs, format > 5).len();
                let (pages, meta) = segment_of(&docs, &sections(&terms, format, start), format);
                let want = expected(&docs, &terms, &dead, format > 5);
                for budget in [0, 3000, 1 << 24] {
                    let found = streamed(&pages, &meta, &mut dead, budget).unwrap();
                    assert!(found == want, "{most} docs, 1/{kill} dead, format {format}, budget {budget}");
                    assert_eq!(pages.pinned(), 0);
                }
            }
        }
    }
}

#[test]
fn a_term_of_a_document_that_is_not_stored_is_refused() {
    let (docs, mut terms) = random_segment(&mut Rng(9), 20);
    let missing = (0..291).map(|o| (2, 7, o)).find(|doc| !docs.contains_key(doc)).unwrap();
    terms.insert(b"zz".to_vec(), Term::from([(key_of(missing), (1, vec![4]))]));
    let (pages, meta) = segment_of(&docs, &sections(&terms, 1, docmap(&docs, false).len()), 1);
    assert!(streamed(&pages, &meta, &mut Dead(BTreeSet::new()), 0).is_err());
}

#[test]
fn a_segment_without_the_lengths_of_its_fields_is_refused() {
    let (docs, terms) = random_segment(&mut Rng(9), 20);
    let (pages, meta) = segment_of(&docs, &sections(&terms, 1, docmap(&docs, false).len()), 1);
    let mut found = Streamed::default();
    assert!(stream(pages, &meta, FIELDS, &mut Dead(BTreeSet::new()), 0, &mut found).is_err());
    assert_eq!(found, Streamed::default());
}

#[test]
fn a_segment_without_terms_gives_its_documents() {
    let docs = random_docs(&mut Rng(3), 40, 900);
    let (pages, entry) = store(&docs, &docmap(&docs, false), 1, &[0]);
    let meta = SegmentMeta::open(pages.clone(), &entry).unwrap();
    let dead = &mut Dead(BTreeSet::new());
    let found = streamed(&pages, &meta, dead, 1 << 20).unwrap();
    assert!(found == expected(&docs, &Terms::new(), dead, false));
}
