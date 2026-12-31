use std::collections::BTreeMap;

use sift_bm25::dict::driver::{DictWriteHost, DictWriterState};
use sift_bm25::dict::fst::FstBuilder;
use sift_bm25::read::{SegmentMeta, TermInfo};
use sift_host::SiftError;
use sift_page::MemPages;

use crate::stored::{Docs, TermSections, docmap, store_with_terms};
use crate::written::{Memory, Term, write_term};

pub type Terms = BTreeMap<Vec<u8>, Term>;

#[derive(Default)]
struct Dictionary {
    sections: TermSections,
    fst: FstBuilder,
}

impl DictWriteHost for Dictionary {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.sections.dict.extend(bytes);
        Ok(())
    }

    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.sections.index.extend(bytes);
        Ok(())
    }

    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError> {
        self.fst.add(term, block_id)
    }
}

pub fn sections(terms: &Terms, format: u8, start: usize) -> TermSections {
    let (newest, packed) = (format >= 11, format >= 4);
    let mut dictionary = Dictionary::default();
    let mut writer = DictWriterState::new(packed, packed, newest, start as u64);
    let mut out = Memory::new(vec![0; start]);
    for (name, term) in terms {
        let TermInfo { meta, inline_positions } = write_term(&mut out, term, newest, Some((packed, newest)));
        writer.add(&mut dictionary, name, &meta, &inline_positions, 1 << 32, 65_535).unwrap();
    }
    writer.flush_block(&mut dictionary, 65_535).unwrap();
    let Dictionary { mut sections, fst } = dictionary;
    if newest {
        let (header, body) = fst.finish();
        sections.fst = [header.to_le_bytes().to_vec(), body].concat();
    }
    TermSections { postings: out.0.split_off(start), root: writer.root, nterms: writer.nterms, ..sections }
}

pub fn segment_of(docs: &Docs, terms: &TermSections, format: u8) -> (MemPages, SegmentMeta) {
    let (pages, entry) = store_with_terms(docs, &docmap(docs, format > 5), format, &[0], terms);
    let meta = SegmentMeta::open(pages.clone(), &entry).unwrap();
    (pages, meta)
}
