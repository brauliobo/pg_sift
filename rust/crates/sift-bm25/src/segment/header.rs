use sift_abi::bytes::{push_u32_le, push_u64_le, u32_at, u64_at};
use sift_abi::engine::CSiftSegEntry;
use sift_abi::ffi::{CSiftExtent, CSiftSectionRef};
use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_SEG_IMMUTABLE};
use sift_f1_store::seg_header::SegHeaderPage;
use sift_host::SiftError;
use sift_host::pg_consts_shared::SIFT_SEGFMT_FMT11;

const SECTIONS: usize = 64;
const SECTION_BYTES: usize = 16;

/// The stored header of a segment: what its pages hold and where.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegmentHeader {
    pub generation: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nterms: u64,
    /// The average document length the stored score bounds were computed with.
    pub avgdl_ref: f32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub live_first: u32,
    pub live_npages: u32,
    pub dict_root_len: u32,
    pub dict_root_off: u64,
    pub docmap: CSiftSectionRef,
    pub postings: CSiftSectionRef,
    pub dict: CSiftSectionRef,
    pub dict_index: CSiftSectionRef,
    pub extents: Vec<CSiftExtent>,
}

impl SegmentHeader {
    /// Reads the used bytes of a header page. Bytes after the extents belong to the owner of the index.
    pub fn decode(block: u32, used: &[u8]) -> Result<Self, SiftError> {
        let page = SegHeaderPage::parse(used);
        let page =
            page.ok_or_else(|| SiftError::corrupt_index(format!("Header block {block} holds {} bytes.", used.len())))?;
        Ok(Self {
            generation: u64_at(used, 0),
            ndocs: u64_at(used, 8),
            sum_dl: u64_at(used, 16),
            nterms: u64_at(used, 24),
            avgdl_ref: f32::from_bits(u32_at(used, 32)),
            sb_lo: u32_at(used, 36),
            sb_hi: u32_at(used, 40),
            live_first: u32_at(used, 44),
            live_npages: u32_at(used, 48),
            dict_root_len: u32_at(used, 52),
            dict_root_off: u64_at(used, 56),
            docmap: section_at(used, 0),
            postings: section_at(used, 1),
            dict: section_at(used, 2),
            dict_index: section_at(used, 3),
            extents: page.extents().map(|e| CSiftExtent { start: e.start, nblocks: e.nblocks }).collect(),
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        let mut out = Vec::new();
        [self.generation, self.ndocs, self.sum_dl, self.nterms].iter().for_each(|&v| push_u64_le(&mut out, v));
        [self.avgdl_ref.to_bits(), self.sb_lo, self.sb_hi, self.live_first, self.live_npages, self.dict_root_len]
            .iter()
            .for_each(|&v| push_u32_le(&mut out, v));
        push_u64_le(&mut out, self.dict_root_off);
        for section in [self.docmap, self.postings, self.dict, self.dict_index] {
            push_u64_le(&mut out, section.off);
            push_u64_le(&mut out, section.len);
        }
        push_u32_le(&mut out, self.extents.len() as u32);
        for extent in &self.extents {
            push_u32_le(&mut out, extent.start);
            push_u32_le(&mut out, extent.nblocks);
        }
        let len = out.len();
        if len > SIFT_PAGE_PAYLOAD {
            let msg = format!(
                "sift: the header page of a segment would take {len} bytes, its page holds {SIFT_PAGE_PAYLOAD}"
            );
            let detail = format!("{} extents and 0 bytes after them.", self.extents.len());
            return Err(SiftError::limit_with_detail(msg, detail));
        }
        Ok(out)
    }

    /// Checks the header against its directory entry and the length of its stream.
    pub fn check(&self, entry: &CSiftSegEntry, stream_len: u64) -> Result<(), SiftError> {
        if entry.kind != SIFT_SEG_IMMUTABLE {
            return Err(SiftError::corrupt_index("The segment is not immutable."));
        }
        if entry.format > SIFT_SEGFMT_FMT11 {
            return Err(SiftError::corrupt_index(format!(
                "Segment format {} is newer than {SIFT_SEGFMT_FMT11}.",
                entry.format
            )));
        }
        if !self.matches(entry) {
            return Err(SiftError::corrupt_index(format!(
                "Header (gen {}, {} docs, SBs {}-{}, avgdl {}) does not match its directory entry.",
                self.generation,
                self.ndocs,
                self.sb_lo,
                self.sb_hi,
                average_length(self.avgdl_ref)
            )));
        }
        if !self.sections_tile(stream_len) {
            return Err(SiftError::corrupt_index(crate::damage::SECTIONS.to_string_lossy()));
        }
        Ok(())
    }

    fn matches(&self, entry: &CSiftSegEntry) -> bool {
        (self.generation, self.ndocs, self.sum_dl, self.sb_lo, self.sb_hi)
            == (entry.generation, entry.ndocs, entry.sum_dl, entry.sb_lo, entry.sb_hi)
            && self.ndocs != 0
            && self.sb_lo <= self.sb_hi
            && (self.avgdl_ref > 0.0 || (self.avgdl_ref == 0.0 && self.sum_dl == 0))
            && self.live_npages != 0
    }

    fn sections_tile(&self, stream_len: u64) -> bool {
        let root_end = (u64::from(self.dict_root_len) * 8).checked_add(self.dict_root_off);
        self.docmap.off == 0
            && self.docmap.len >= 4
            && self.postings.off == self.docmap.len
            && Some(self.dict.off) == self.postings.off.checked_add(self.postings.len)
            && root_end.is_some_and(|end| end <= stream_len)
    }
}

/// The on-disk header diagnostic prints avgdl with six significant digits (%g).
fn average_length(value: f32) -> String {
    let scientific = format!("{value:.5e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else { return scientific.to_lowercase() };
    let exponent = exponent.parse::<i32>().unwrap_or_default();
    if !(-4..6).contains(&exponent) {
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        return format!("{mantissa}e{exponent:+03}");
    }
    let fixed = format!("{value:.*}", (5 - exponent) as usize);
    if fixed.contains('.') { fixed.trim_end_matches('0').trim_end_matches('.').to_owned() } else { fixed }
}

fn section_at(used: &[u8], i: usize) -> CSiftSectionRef {
    let at = SECTIONS + i * SECTION_BYTES;
    CSiftSectionRef { off: u64_at(used, at), len: u64_at(used, at + 8) }
}
