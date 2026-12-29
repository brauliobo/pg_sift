//! Safe write-buffer multi-piece document assembler and page-totals accumulator
//! drained from `src/bm25/wread.c` into `#![forbid(unsafe_code)]` Rust.

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_host::SiftError;

use crate::SIFT_MAX_FIELDS;
use crate::wbuf_codec::{
    WBUF_DOC_HDR_SIZE, WBUF_POS_HAS_EMPTY, WBUF_POS_LEN_MASK, wbuf_fdl_bytes, wbuf_pos_bmap_bytes,
    wbuf_rec_raw_size,
};
use crate::wbuf_read::{
    SIFT_WBUF_CONT, SIFT_WBUF_DELETED, SIFT_WBUF_FIELDDL, SIFT_WBUF_POS, wbuf_decode_pos_lens,
    wbuf_parse_rec,
};

const SIFT_WBUFPAGE_SPANS: u16 = 0x0002;

#[inline]
fn corrupt(msg: String) -> SiftError {
    SiftError::corrupt_index(msg)
}

/// Host page-advancement callback for `WbufReaderDriver`.
pub trait WbufPageHost {
    /// Loads the next non-skipped page into `page_buf`, returning `Some((used_recs, pflags, has_nextblk))`
    /// or `None` at end-of-segment. Skipped page totals are accounted before returning.
    fn next_page(&mut self, force: bool) -> Result<Option<(usize, u16, bool)>, SiftError>;
    fn page_recs(&self) -> &[u8];
}

/// Decoded document view produced by `WbufReaderDriver::next_doc`.
#[derive(Copy, Clone, Debug)]
pub struct DecodedWbufDoc {
    pub tid_bytes: [u8; 6],
    pub dl: u16,
    pub nfields: u8,
    pub deleted: bool,
    pub has_pos: bool,
    pub assembled: bool,
    pub nterms: u32,
    pub fdl_off: usize,
    pub hash_off: usize,
    pub tf_off: usize,
    pub len_off: usize,
    pub terms_off: usize,
    pub pos_off: usize,
}

/// Safe write-buffer reader state (`SiftWbufReader` piece assembler & totals).
#[derive(Debug, Default)]
pub struct WbufReaderDriver {
    pub seg_gen: u64,
    pub need_pos: bool,
    pub pos: usize,
    pub used: usize,
    pub pflags: u16,
    pub has_nextblk: bool,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nwalked: u64,
    pub skipped_fdocs: u64,
    pub skipped_fsum: [u64; SIFT_MAX_FIELDS],
    pub ahash: Vec<u32>,
    pub atf: Vec<u8>,
    pub alen: Vec<u8>,
    pub aterms: Vec<u8>,
    pub aposlen: Vec<u16>,
    pub apos: Vec<u8>,
    pub afdl: [u16; SIFT_MAX_FIELDS],
}

impl WbufReaderDriver {
    pub fn new(seg_gen: u64) -> Self {
        Self::with_need_pos(seg_gen, true)
    }

    pub fn with_need_pos(seg_gen: u64, need_pos: bool) -> Self {
        Self {
            seg_gen,
            need_pos,
            ..Self::default()
        }
    }

    pub fn note_page(
        &mut self,
        ndocs: u64,
        sum_dl: u64,
        skipped: bool,
        nfdocs: u64,
        sum_fdl: &[u32],
    ) {
        self.ndocs += ndocs;
        self.sum_dl += sum_dl;
        if !skipped {
            self.nwalked += ndocs;
        } else {
            self.skipped_fdocs += nfdocs;
            for (dst, &src) in self.skipped_fsum.iter_mut().zip(sum_fdl.iter()) {
                *dst += u64::from(src);
            }
        }
    }

    fn append_piece(
        &mut self,
        rec: &[u8],
        has_pos: &mut bool,
        decode_pos: bool,
    ) -> Result<(), SiftError> {
        let flags = u16_at(rec, 6);
        let nterms = usize::from(u16_at(rec, 8));
        let termbytes = usize::from(u16_at(rec, 12));
        let nfields = if (flags & SIFT_WBUF_FIELDDL) != 0 {
            usize::from(u16_at(rec, 14))
        } else {
            0
        };
        let hash_off = WBUF_DOC_HDR_SIZE + wbuf_fdl_bytes(nfields);
        let tf_off = hash_off + nterms * 4;
        let len_off = tf_off + nterms;
        let terms_off = len_off + nterms;

        self.ahash.reserve(nterms);
        for i in 0..nterms {
            self.ahash.push(u32_at(rec, hash_off + i * 4));
        }
        self.atf.extend_from_slice(&rec[tf_off..tf_off + nterms]);
        self.alen.extend_from_slice(&rec[len_off..len_off + nterms]);
        self.aterms
            .extend_from_slice(&rec[terms_off..terms_off + termbytes]);

        if decode_pos && (flags & SIFT_WBUF_POS) != 0 {
            let base = wbuf_rec_raw_size(nterms, termbytes, nfields);
            let hdr = u16_at(rec, base);
            let has_empty = (hdr & WBUF_POS_HAS_EMPTY) != 0;
            let pb = usize::from(hdr & WBUF_POS_LEN_MASK);
            let pd_off = base + 2 + wbuf_pos_bmap_bytes(nterms, has_empty);
            let prev = self.aposlen.len();
            self.aposlen.resize(prev + nterms, 0);
            wbuf_decode_pos_lens(
                rec,
                nterms,
                nfields,
                termbytes,
                Some(&mut self.aposlen[prev..prev + nterms]),
            )
            .map_err(corrupt)?;
            if pb > 0 {
                self.apos.extend_from_slice(&rec[pd_off..pd_off + pb]);
            }
        } else {
            *has_pos = false;
        }
        Ok(())
    }

    /// Reads the next logical document (reassembling continuation pieces across pages if needed).
    pub fn next_doc<H: WbufPageHost>(
        &mut self,
        host: &mut H,
    ) -> Result<Option<DecodedWbufDoc>, SiftError> {
        loop {
            if self.pos >= self.used {
                let Some((used, pflags, has_nextblk)) = host.next_page(false)? else {
                    return Ok(None);
                };
                self.pos = 0;
                self.used = used;
                self.pflags = pflags;
                self.has_nextblk = has_nextblk;
                continue;
            }
            let recs = host.page_recs();
            let parsed = wbuf_parse_rec(&recs[..self.used], self.pos).map_err(corrupt)?;
            let rec_start = self.pos;
            let rec = &recs[rec_start..rec_start + parsed.size];
            let flags = u16_at(rec, 6);
            if (flags & SIFT_WBUF_CONT) != 0 {
                return Err(corrupt(format!(
                    "A continuation record of segment {} has no first piece.",
                    self.seg_gen
                )));
            }
            let mut tid_bytes = [0u8; 6];
            tid_bytes.copy_from_slice(&rec[0..6]);
            let nterms = usize::from(u16_at(rec, 8));
            let dl = u16_at(rec, 10);
            let termbytes = usize::from(u16_at(rec, 12));
            let deleted = (flags & SIFT_WBUF_DELETED) != 0;
            let mut has_pos = (flags & SIFT_WBUF_POS) != 0;
            let nfields = if (flags & SIFT_WBUF_FIELDDL) != 0 {
                u16_at(rec, 14) as u8
            } else {
                0
            };
            self.pos += parsed.size;

            if self.pos < self.used || (self.pflags & SIFT_WBUFPAGE_SPANS) == 0 || !self.has_nextblk
            {
                let nf_u = usize::from(nfields);
                let fdl_off = rec_start + WBUF_DOC_HDR_SIZE;
                let hash_off = fdl_off + wbuf_fdl_bytes(nf_u);
                let tf_off = hash_off + nterms * 4;
                let len_off = tf_off + nterms;
                let terms_off = len_off + nterms;
                let mut pos_off = 0usize;
                let decode_pos = has_pos && self.need_pos && !deleted;
                has_pos = decode_pos;
                if decode_pos {
                    self.aposlen.resize(nterms, 0);
                    wbuf_decode_pos_lens(
                        rec,
                        nterms,
                        nf_u,
                        termbytes,
                        Some(&mut self.aposlen[..nterms]),
                    )
                    .map_err(corrupt)?;
                    let base = wbuf_rec_raw_size(nterms, termbytes, nf_u);
                    let hdr = u16_at(rec, base);
                    let has_empty = (hdr & WBUF_POS_HAS_EMPTY) != 0;
                    pos_off = rec_start + base + 2 + wbuf_pos_bmap_bytes(nterms, has_empty);
                }
                return Ok(Some(DecodedWbufDoc {
                    tid_bytes,
                    dl,
                    nfields,
                    deleted,
                    has_pos,
                    assembled: false,
                    nterms: nterms as u32,
                    fdl_off,
                    hash_off,
                    tf_off,
                    len_off,
                    terms_off,
                    pos_off,
                }));
            }

            // Multi-piece document spanning into the next page.
            self.ahash.clear();
            self.atf.clear();
            self.alen.clear();
            self.aterms.clear();
            self.aposlen.clear();
            self.apos.clear();
            if nfields > 0 {
                for f in 0..usize::from(nfields) {
                    self.afdl[f] = u16_at(rec, WBUF_DOC_HDR_SIZE + f * 2);
                }
            }
            let decode_pos = self.need_pos && !deleted;
            let first_rec = rec.to_vec();
            self.append_piece(&first_rec, &mut has_pos, decode_pos)?;
            loop {
                if self.pos < self.used || (self.pflags & SIFT_WBUFPAGE_SPANS) == 0 {
                    break;
                }
                let Some((used, pflags, has_nextblk)) = host.next_page(true)? else {
                    break;
                };
                self.pos = 0;
                self.used = used;
                self.pflags = pflags;
                self.has_nextblk = has_nextblk;
                if self.pos >= self.used {
                    break;
                }
                let next_recs = host.page_recs();
                let np = wbuf_parse_rec(&next_recs[..self.used], self.pos).map_err(corrupt)?;
                let nrec = &next_recs[self.pos..self.pos + np.size];
                let nflags = u16_at(nrec, 6);
                if (nflags & SIFT_WBUF_CONT) == 0 {
                    break;
                }
                self.pos += np.size;
                let piece_copy = nrec.to_vec();
                self.append_piece(&piece_copy, &mut has_pos, decode_pos)?;
            }
            return Ok(Some(DecodedWbufDoc {
                tid_bytes,
                dl,
                nfields,
                deleted,
                has_pos,
                assembled: true,
                nterms: self.ahash.len() as u32,
                fdl_off: 0,
                hash_off: 0,
                tf_off: 0,
                len_off: 0,
                terms_off: 0,
                pos_off: 0,
            }));
        }
    }
}
