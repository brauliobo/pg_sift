use std::collections::BTreeMap;

use sift_abi::engine::CSiftSegEntry;
use sift_abi::ffi::CSiftSectionRef;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::abi_consts::SIFT_SEG_DIRTY;
use sift_bm25::bitmap::ContainerType;
use sift_bm25::bitmap::chunk::chunk_encode;
use sift_bm25::seg_abi_consts::{SIFT_ATTR_HAS_FIELDDL, SIFT_FIELDDL_MAGIC};
use sift_bm25::segment::header::SegmentHeader;
use sift_bm25::segment::{dl_row_bytes, encode_dl_row};
use sift_f1_store::store_host_wire_types::SIFT_PT_LIVE;
use sift_host::SIFT_PAGE_DATA_OFFSET;
use sift_host::pg_consts::SIFT_PT_SEGHEADER;
use sift_host::pg_consts_shared::SIFT_PT_DATA;
use sift_page::{ByteSink, MemPages, PageId, PageSink, StreamWriter, init_page, set_used};

pub const GENERATION: u64 = 3;
pub const FIELDS: usize = 2;

/// (superblock, page, row) to the length of the document and of its fields.
pub type Docs = BTreeMap<(u32, u8, u16), [u16; 1 + FIELDS]>;

pub struct Rng(pub u64);

impl Rng {
    pub fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

pub fn random_docs(rng: &mut Rng, most: u64, longest: u64) -> Docs {
    let mut docs = Docs::new();
    for sb in [2, 3, 7] {
        for _ in 0..rng.below(most) + 1 {
            let dl = rng.below(longest) as u16;
            let title = rng.below(u64::from(dl) + 1) as u16;
            docs.insert((sb, rng.below(256) as u8, rng.below(291) as u16), [dl, title, dl - title]);
        }
    }
    docs
}

pub fn superblock(docs: &Docs, sb: u32) -> BTreeMap<u8, BTreeMap<u16, [u16; 1 + FIELDS]>> {
    let mut pages = BTreeMap::<_, BTreeMap<_, _>>::new();
    for (&(_, page, row), &dl) in docs.range((sb, 0, 0)..(sb + 1, 0, 0)) {
        pages.entry(page).or_default().insert(row, dl);
    }
    pages
}

pub fn length_rows(pages: &BTreeMap<u8, BTreeMap<u16, [u16; 1 + FIELDS]>>, column: usize) -> (i32, Vec<u8>) {
    let longest = pages.values().flat_map(BTreeMap::values).map(|dl| dl[column]).max().unwrap();
    let code = if longest < 16 {
        2
    } else if longest < 256 {
        1
    } else {
        0
    };
    let mut out = Vec::new();
    for rows in pages.values() {
        let mut lengths = vec![0; usize::from(*rows.keys().last().unwrap()) + 1];
        rows.iter().for_each(|(&row, dl)| lengths[usize::from(row)] = dl[column]);
        let at = out.len();
        out.resize(at + dl_row_bytes(code, lengths.len()), 0);
        encode_dl_row(&lengths, &mut out[at..], code);
    }
    (code, out)
}

pub fn docmap(docs: &Docs, fields: bool) -> Vec<u8> {
    let (mut out, mut dir, mut field_dir) = (Vec::new(), Vec::new(), Vec::new());
    let superblocks = [2, 3, 7];
    let mut field_rows = Vec::new();
    for sb in superblocks {
        let pages = superblock(docs, sb);
        let (mut mask, mut rows) = ([0; 4], Vec::new());
        for (&page, offsets) in &pages {
            mask[usize::from(page) / 64] |= 1 << (page % 64);
            let mut row = [0u64; 8];
            offsets.keys().for_each(|&o| row[usize::from(o) / 64] |= 1 << (o % 64));
            rows.extend(row);
        }
        let count: usize = pages.values().map(BTreeMap::len).sum();
        let chunk = chunk_encode(&mask, &rows, ContainerType::Auto);
        let (code, lengths) = length_rows(&pages, 0);
        dir.extend(
            sb.to_le_bytes().into_iter().chain((count as u32).to_le_bytes()).chain((out.len() as u64).to_le_bytes()),
        );
        out.extend((count as u32 | (code as u32) << 30).to_le_bytes());
        out.extend((chunk.len() as u32).to_le_bytes());
        out.extend(chunk);
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend(lengths);
        out.resize(out.len().next_multiple_of(4), 0);
        field_rows.extend((1..=FIELDS).map(|f| length_rows(&pages, f)));
    }
    if !fields {
        out.extend(dir);
        out.extend((superblocks.len() as u32).to_le_bytes());
        return out;
    }
    let recs_end = out.len() as u64;
    for (code, rows) in field_rows {
        field_dir.extend((out.len() as u64).to_le_bytes());
        field_dir.extend((rows.len() as u32).to_le_bytes());
        field_dir.extend([code as u8, 0, 0, 0]);
        out.extend(rows);
    }
    out.resize(out.len().next_multiple_of(4), 0);
    out.extend(dir);
    let field_dir_off = out.len() as u64;
    out.extend(field_dir);
    out.extend(SIFT_FIELDDL_MAGIC.to_le_bytes());
    out.extend((FIELDS as u32).to_le_bytes());
    out.extend(field_dir_off.to_le_bytes());
    out.extend([5u64, 6].into_iter().chain([0; 14]).chain([7, 8]).chain([0; 14]).flat_map(u64::to_le_bytes));
    out.extend(recs_end.to_le_bytes());
    out.extend(SIFT_ATTR_HAS_FIELDDL.to_le_bytes());
    out.extend((superblocks.len() as u32).to_le_bytes());
    out
}

/// The sections of a segment that hold its terms, in the order they are stored in.
#[derive(Default)]
pub struct TermSections {
    pub postings: Vec<u8>,
    pub dict: Vec<u8>,
    pub index: Vec<u8>,
    pub root: Vec<u64>,
    pub fst: Vec<u8>,
    pub nterms: u64,
}

pub fn store(docs: &Docs, docmap: &[u8], format: u8, live: &[u8]) -> (MemPages, CSiftSegEntry) {
    store_with_terms(docs, docmap, format, live, &TermSections::default())
}

pub fn store_with_terms(
    docs: &Docs,
    docmap: &[u8],
    format: u8,
    live: &[u8],
    terms: &TermSections,
) -> (MemPages, CSiftSegEntry) {
    let mut pages = MemPages::new();
    let mut stream = StreamWriter::new(pages.clone(), PageId::new(SIFT_PT_DATA, GENERATION));
    let mut sections = [CSiftSectionRef::default(); 4];
    let mut end = 0;
    for (section, bytes) in sections.iter_mut().zip([docmap, &terms.postings, &terms.dict, &terms.index]) {
        *section = CSiftSectionRef { off: end, len: bytes.len() as u64 };
        end += section.len;
        stream.write(bytes).unwrap();
    }
    stream.write(&terms.root.iter().flat_map(|prefix| prefix.to_le_bytes()).collect::<Vec<_>>()).unwrap();
    stream.write(&terms.fst).unwrap();
    let [docmap, postings, dict, dict_index] = sections;
    let extents = stream.finish().unwrap();
    let live_pages = pages.clone();
    let mut run = StreamWriter::new(live_pages, PageId::new(SIFT_PT_LIVE as u16, GENERATION));
    run.write(live).unwrap();
    let run = run.finish().unwrap()[0];
    let header = SegmentHeader {
        generation: GENERATION,
        ndocs: docs.len() as u64,
        sum_dl: docs.values().map(|dl| u64::from(dl[0])).sum(),
        avgdl_ref: 1.0,
        sb_lo: 2,
        sb_hi: 7,
        live_first: run.start,
        live_npages: run.nblocks,
        nterms: terms.nterms,
        dict_root_len: terms.root.len() as u32,
        dict_root_off: end,
        docmap,
        postings,
        dict,
        dict_index,
        extents,
        ..Default::default()
    };
    let bytes = header.encode().unwrap();
    let mut page = pages.new_page().unwrap();
    init_page(&mut page, PageId::new(SIFT_PT_SEGHEADER, GENERATION));
    page[usize::from(SIFT_PAGE_DATA_OFFSET)..][..bytes.len()].copy_from_slice(&bytes);
    set_used(&mut page, bytes.len()).unwrap();
    let block = pages.reserve(1, 1).unwrap().start;
    pages.write(sift_host::BlockNo::new(block), page).unwrap();
    let entry = CSiftSegEntry {
        generation: GENERATION,
        kind: SIFT_SEG_IMMUTABLE,
        format,
        header_blk: block,
        sb_lo: 2,
        sb_hi: 7,
        ndocs: header.ndocs,
        sum_dl: header.sum_dl,
        flags: SIFT_SEG_DIRTY,
        ..Default::default()
    };
    (pages, entry)
}
