//! Safe write-buffer multi-piece document assembler and page-totals accumulator

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_host::SiftError;

use crate::SIFT_MAX_FIELDS;
use crate::abi_consts::{SIFT_WBUFPAGE_DELETED, SIFT_WBUFPAGE_SPANS, SIFT_WBUFPAGE_WIDE};
use crate::wbuf_codec::{
    WBUF_DOC_HDR_SIZE, WBUF_POS_HAS_EMPTY, WBUF_POS_LEN_MASK, wbuf_bloom_probes, wbuf_fdl_bytes, wbuf_pos_bmap_bytes,
    wbuf_rec_raw_size,
};
use crate::wbuf_read::{
    SIFT_WBUF_CONT, SIFT_WBUF_DELETED, SIFT_WBUF_FIELDDL, SIFT_WBUF_HDR_BASE, SIFT_WBUF_HDR_WIDE, SIFT_WBUF_POS,
    wbuf_decode_pos_lens, wbuf_parse_rec,
};
use sift_host::corrupt_index as corrupt;

/// The page a [`WbufPageHost`] moved to: its record bytes, its flags, and whether its lane goes on after it.
#[derive(Copy, Clone, Debug)]
pub struct WbufPage {
    pub used: usize,
    pub flags: u16,
    pub has_next: bool,
}

/// Whether a page with this filter can hold a wanted document.
pub type PageFilter<'a> = &'a mut dyn FnMut(WbufBloom<'_>) -> bool;

pub trait WbufPageHost {
    /// Moves to the next page that passes `filter` or has none, and adds it, and every page left out
    /// before it, to `totals`.
    fn next_page(&mut self, filter: PageFilter<'_>, totals: &mut WbufTotals) -> Result<Option<WbufPage>, SiftError>;
    fn page_recs(&self) -> &[u8];
}

/// Totals of the pages passed, from their headers.
#[derive(Clone, Debug, Default)]
pub struct WbufTotals {
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nwalked: u64,
    pub skipped_fdocs: u64,
    pub skipped_fsum: [u64; SIFT_MAX_FIELDS],
}

impl WbufTotals {
    /// Adds the page with this header. `skipped` pages also add the totals of their fields, when the
    /// format keeps them: nobody reads their documents.
    pub fn add_page(&mut self, header: &[u8], skipped: bool, has_field_totals: bool) {
        let ndocs = u64::from(u16_at(header, 4));
        self.ndocs += ndocs;
        self.sum_dl += u64::from(u32_at(header, 8));
        if !skipped {
            self.nwalked += ndocs;
        } else if has_field_totals {
            let fields = &header[SIFT_WBUF_HDR_WIDE..];
            self.skipped_fdocs += u64::from(u32_at(fields, SIFT_MAX_FIELDS * 4));
            for (f, sum) in self.skipped_fsum.iter_mut().enumerate() {
                *sum += u64::from(u32_at(fields, f * 4));
            }
        }
    }
}

/// The bloom filter of the term hashes of a page.
#[derive(Copy, Clone, Debug)]
pub struct WbufBloom<'a>(&'a [[u8; 8]]);

impl<'a> WbufBloom<'a> {
    /// The filter in a page header, or `None` for a page that has to be read whatever it holds.
    #[must_use]
    pub fn of_page(header: &'a [u8]) -> Option<Self> {
        let flags = u16_at(header, 6);
        if (flags & (SIFT_WBUFPAGE_SPANS | SIFT_WBUFPAGE_DELETED)) != 0 {
            return None;
        }
        let bytes = if (flags & SIFT_WBUFPAGE_WIDE) != 0 {
            &header[SIFT_WBUF_HDR_BASE..SIFT_WBUF_HDR_WIDE]
        } else {
            &header[16..SIFT_WBUF_HDR_BASE]
        };
        Some(Self(bytes.as_chunks().0))
    }

    #[inline]
    #[must_use]
    pub fn has(&self, hash: u32) -> bool {
        let (a, b) = wbuf_bloom_probes(self.0.len(), hash);
        let bit = |at: usize| (u64::from_le_bytes(self.0[at >> 6]) >> (at & 63)) & 1;
        (bit(a) & bit(b)) != 0
    }
}

/// One document. Its slices have one entry for each term, in the order of the terms' hashes.
#[derive(Copy, Clone, Debug)]
pub struct WbufDoc<'a> {
    /// The row's address: block << 16 | offset.
    pub key: u64,
    pub dl: u16,
    pub deleted: bool,
    /// Whether the document has its positions, and the reader was asked for them.
    pub has_pos: bool,
    /// The length of each field, empty for a document of an older build.
    pub field_dl: &'a [[u8; 2]],
    pub hashes: &'a [[u8; 4]],
    pub tfs: &'a [u8],
    pub lens: &'a [u8],
    pub terms: &'a [u8],
    pub poslens: &'a [u16],
    pub pos: &'a [u8],
}

#[derive(Copy, Clone, Debug)]
pub struct WbufTerm<'a> {
    pub hash: u32,
    pub tf: u8,
    pub term: &'a [u8],
    pub pos: &'a [u8],
}

impl<'a> WbufDoc<'a> {
    pub fn field_lens(&self) -> impl ExactSizeIterator<Item = u16> + use<'a> {
        self.field_dl.iter().map(|&dl| u16::from_le_bytes(dl))
    }

    pub fn terms(&self) -> impl Iterator<Item = WbufTerm<'a>> + use<'a> {
        let (mut terms, mut pos, poslens) = (self.terms, self.pos, self.poslens);
        self.hashes.iter().zip(self.tfs).zip(self.lens).enumerate().map(move |(i, ((&hash, &tf), &len))| {
            let (term, pos_bytes);
            (term, terms) = terms.split_at(usize::from(len));
            (pos_bytes, pos) = pos.split_at(poslens.get(i).map_or(0, |&n| usize::from(n)));
            WbufTerm { hash: u32::from_le_bytes(hash), tf, term, pos: pos_bytes }
        })
    }

    #[must_use]
    pub fn has_term(&self, hash: u32, term: &[u8]) -> bool {
        self.terms().take_while(|t| t.hash <= hash).any(|t| t.hash == hash && t.term == term)
    }
}

/// Where the parts of a document are: in the page, or in the buffers of the reader when it was assembled.
#[derive(Copy, Clone, Debug)]
struct DocParts {
    key: u64,
    dl: u16,
    deleted: bool,
    has_pos: bool,
    assembled: bool,
    nfields: usize,
    nterms: usize,
    fields_off: usize,
    terms_len: usize,
    pos_off: usize,
    pos_len: usize,
}

/// Safe write-buffer reader state (`SiftWbufReader` piece assembler & totals).
#[derive(Debug, Default)]
pub struct WbufReaderDriver {
    seg_gen: u64,
    need_pos: bool,
    pos: usize,
    page: Option<WbufPage>,
    totals: WbufTotals,
    hashes: Vec<[u8; 4]>,
    tfs: Vec<u8>,
    lens: Vec<u8>,
    terms: Vec<u8>,
    poslens: Vec<u16>,
    pos_bytes: Vec<u8>,
    field_dl: [[u8; 2]; SIFT_MAX_FIELDS],
}

impl WbufReaderDriver {
    #[must_use]
    pub fn new(seg_gen: u64, need_pos: bool) -> Self {
        Self { seg_gen, need_pos, ..Self::default() }
    }

    #[must_use]
    pub const fn totals(&self) -> &WbufTotals {
        &self.totals
    }

    fn append_piece(&mut self, rec: &[u8], decode_pos: bool) -> Result<bool, SiftError> {
        let flags = u16_at(rec, 6);
        let nterms = usize::from(u16_at(rec, 8));
        let termbytes = usize::from(u16_at(rec, 12));
        let nfields = if (flags & SIFT_WBUF_FIELDDL) != 0 { usize::from(u16_at(rec, 14)) } else { 0 };
        let parts = &rec[WBUF_DOC_HDR_SIZE + wbuf_fdl_bytes(nfields)..];
        let (hashes, parts) = parts.split_at(nterms * 4);
        let (tfs, parts) = parts.split_at(nterms);
        let (lens, parts) = parts.split_at(nterms);
        self.hashes.extend_from_slice(hashes.as_chunks().0);
        self.tfs.extend_from_slice(tfs);
        self.lens.extend_from_slice(lens);
        self.terms.extend_from_slice(&parts[..termbytes]);
        if !decode_pos || (flags & SIFT_WBUF_POS) == 0 {
            return Ok(false);
        }
        let prev = self.poslens.len();
        self.poslens.resize(prev + nterms, 0);
        wbuf_decode_pos_lens(rec, nterms, nfields, termbytes, Some(&mut self.poslens[prev..])).map_err(corrupt)?;
        let (off, len) = pos_range(rec, nterms, termbytes, nfields);
        self.pos_bytes.extend_from_slice(&rec[off..off + len]);
        Ok(true)
    }

    /// Whether a document that ended the bytes read so far goes on in the next page of the lane.
    fn spans(&self, page: WbufPage) -> bool {
        self.pos >= page.used && (page.flags & SIFT_WBUFPAGE_SPANS) != 0
    }

    fn turn<H: WbufPageHost>(&mut self, host: &mut H, filter: PageFilter<'_>) -> Result<Option<WbufPage>, SiftError> {
        self.page = host.next_page(filter, &mut self.totals)?;
        self.pos = 0;
        Ok(self.page)
    }

    /// Reads the next document of the pages that pass `filter`, and joins its pieces when it spans pages.
    pub fn next_doc<'a, H: WbufPageHost>(
        &'a mut self,
        host: &'a mut H,
        filter: PageFilter<'_>,
    ) -> Result<Option<WbufDoc<'a>>, SiftError> {
        let Some(d) = self.locate(host, filter)? else {
            return Ok(None);
        };
        let (field_dl, hashes, tfs, lens, terms, pos) = if d.assembled {
            (
                &self.field_dl[..d.nfields],
                &self.hashes[..],
                &self.tfs[..],
                &self.lens[..],
                &self.terms[..],
                &self.pos_bytes[..],
            )
        } else {
            let recs = host.page_recs();
            let (fields, parts) = recs[d.fields_off..].split_at(wbuf_fdl_bytes(d.nfields));
            let (hashes, parts) = parts.split_at(d.nterms * 4);
            let (tfs, parts) = parts.split_at(d.nterms);
            let (lens, parts) = parts.split_at(d.nterms);
            let pos = &recs[d.pos_off..d.pos_off + d.pos_len];
            (&fields.as_chunks().0[..d.nfields], hashes.as_chunks().0, tfs, lens, &parts[..d.terms_len], pos)
        };
        let poslens = if d.has_pos { &self.poslens[..] } else { &[] };
        let (key, dl, deleted, has_pos) = (d.key, d.dl, d.deleted, d.has_pos);
        Ok(Some(WbufDoc { key, dl, deleted, has_pos, field_dl, hashes, tfs, lens, terms, poslens, pos }))
    }

    fn locate<H: WbufPageHost>(&mut self, host: &mut H, filter: PageFilter<'_>) -> Result<Option<DocParts>, SiftError> {
        let page = loop {
            if let Some(page) = self.page.filter(|page| self.pos < page.used) {
                break page;
            }
            if self.turn(host, filter)?.is_none() {
                return Ok(None);
            }
        };
        let recs = &host.page_recs()[..page.used];
        let start = self.pos;
        let parsed = wbuf_parse_rec(recs, start).map_err(corrupt)?;
        let rec = &recs[start..start + parsed.size];
        if (parsed.flags & SIFT_WBUF_CONT) != 0 {
            return Err(corrupt(format!("A continuation record of segment {} has no first piece.", self.seg_gen)));
        }
        self.pos += parsed.size;
        let [hi, lo, offset] = parsed.tid_words.map(u64::from);
        let (nterms, terms_len) = (usize::from(parsed.nterms), usize::from(parsed.term_bytes));
        let nfields = usize::from(parsed.nfields);
        let deleted = (parsed.flags & SIFT_WBUF_DELETED) != 0;
        let decode_pos = self.need_pos && !deleted;
        let mut doc = DocParts {
            key: hi << 32 | lo << 16 | offset,
            dl: parsed.dl,
            deleted,
            has_pos: decode_pos && (parsed.flags & SIFT_WBUF_POS) != 0,
            assembled: false,
            nfields,
            nterms,
            fields_off: start + WBUF_DOC_HDR_SIZE,
            terms_len,
            pos_off: start,
            pos_len: 0,
        };
        if !self.spans(page) || !page.has_next {
            if doc.has_pos {
                self.poslens.resize(nterms, 0);
                wbuf_decode_pos_lens(rec, nterms, nfields, terms_len, Some(&mut self.poslens)).map_err(corrupt)?;
                let (off, len) = pos_range(rec, nterms, terms_len, nfields);
                (doc.pos_off, doc.pos_len) = (start + off, len);
            }
            return Ok(Some(doc));
        }
        self.clear_pieces();
        let fields = &rec[WBUF_DOC_HDR_SIZE..WBUF_DOC_HDR_SIZE + nfields * 2];
        self.field_dl[..nfields].copy_from_slice(fields.as_chunks().0);
        doc.assembled = true;
        doc.has_pos = self.append_piece(rec, decode_pos)?;
        let mut page = page;
        while self.spans(page) {
            match self.turn(host, &mut |_| true)? {
                Some(next) if next.used > 0 => page = next,
                _ => break,
            }
            let recs = &host.page_recs()[..page.used];
            let piece = wbuf_parse_rec(recs, 0).map_err(corrupt)?;
            if (piece.flags & SIFT_WBUF_CONT) == 0 {
                break;
            }
            self.pos = piece.size;
            doc.has_pos &= self.append_piece(&recs[..piece.size], decode_pos)?;
        }
        Ok(Some(doc))
    }

    fn clear_pieces(&mut self) {
        self.hashes.clear();
        self.tfs.clear();
        self.lens.clear();
        self.terms.clear();
        self.poslens.clear();
        self.pos_bytes.clear();
    }
}

/// Where the position bytes of a record are in it, and how many.
fn pos_range(rec: &[u8], nterms: usize, term_bytes: usize, nfields: usize) -> (usize, usize) {
    let base = wbuf_rec_raw_size(nterms, term_bytes, nfields);
    let head = u16_at(rec, base);
    let has_empty = (head & WBUF_POS_HAS_EMPTY) != 0;
    (base + 2 + wbuf_pos_bmap_bytes(nterms, has_empty), usize::from(head & WBUF_POS_LEN_MASK))
}
