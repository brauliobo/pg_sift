//! Term dictionary writer (`SiftDictWriter`), matching `src/bm25/dict/write.c`.

use sift_abi::varint::put_varint;
use sift_abi::varint::write_varint;
use sift_host::SiftError;

use crate::SIFT_MAX_TERM_BYTES;
use crate::dict::fst::{FstBuilder, FstHeader, SIFT_FST_MAGIC, SIFT_FST_VERSION};
use crate::dict::{
    DictIdxEntry, DictSections, SIFT_DICT_BLOCK, SIFT_DICT_BLOCK_MAX_BYTES, SIFT_DICT_PACKED,
    SIFT_DICT_POS2, SIFT_DICT_ROOT_FANOUT, SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_FMT11,
    SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_POS2, SIFT_TERM_POS64, TermInfo, dict_pack_key,
    prefix8,
};
use crate::stream::{PageSink, Spool, StreamWriter};
use crate::varint::align4;

/// Streaming term dictionary writer (`SiftDictWriter`).
#[derive(Debug)]
pub struct DictWriter {
    packed: bool,
    pos2: bool,
    fmt64: bool,
    fst: Option<FstBuilder>,
    dict_spool: Spool,
    idx_spool: Spool,
    dict_len: u64,
    blk: Vec<u8>,
    nblk: usize,
    blk_post: u64,
    post_end: u64,
    prev: Vec<u8>,
    has_prev: bool,
    nterms: u64,
    nslots: u32,
    nidx: u64,
    root: Vec<u64>,
}

impl DictWriter {
    pub fn begin(post_start: u64, packed: bool, pos2: bool, fmt64: bool) -> Self {
        Self {
            packed,
            pos2,
            fmt64,
            fst: fmt64.then(FstBuilder::new),
            dict_spool: Spool::new(),
            idx_spool: Spool::new(),
            dict_len: 0,
            blk: Vec::with_capacity(1024),
            nblk: 0,
            blk_post: post_start,
            post_end: post_start,
            prev: Vec::new(),
            has_prev: false,
            nterms: 0,
            nslots: 0,
            nidx: 0,
            root: Vec::new(),
        }
    }

    pub const fn nslots(&self) -> u32 {
        self.nslots
    }

    fn flush_block(&mut self) -> Result<(), SiftError> {
        if self.nblk == 0 {
            return Ok(());
        }
        let mut hdr = [0u8; 16];
        let vlen = write_varint(&mut hdr[3..], self.blk_post);
        let hlen = 3 + vlen;
        let total = hlen + self.blk.len();
        if total > SIFT_DICT_BLOCK_MAX_BYTES {
            return Err(SiftError::limit(
                format!(
                    "dictionary block takes {total} bytes, over max {SIFT_DICT_BLOCK_MAX_BYTES}"
                ),
                "Reduce term sizes or split segment.",
            ));
        }
        hdr[0] = (total & 0xFF) as u8;
        hdr[1] = (total >> 8) as u8;
        hdr[2] = (self.nblk as u8)
            | (if self.packed { SIFT_DICT_PACKED } else { 0 })
            | (if self.pos2 { SIFT_DICT_POS2 } else { 0 });
        self.dict_spool.write(&hdr[..hlen])?;
        self.dict_spool.write(&self.blk)?;
        self.dict_len += total as u64;
        self.blk.clear();
        self.nblk = 0;
        Ok(())
    }

    fn put_entry(&mut self, term: &[u8], shared: usize, info: &TermInfo) {
        let inl = (info.flags & SIFT_TERM_INLINE) != 0;
        let suffix = term.len() - shared;
        if self.packed {
            self.blk
                .push((shared.min(15) as u8) | (((suffix - 1).min(15) as u8) << 4));
            if shared >= 15 {
                self.blk.push(shared as u8);
            }
            if suffix > 15 {
                self.blk.push((suffix - 1) as u8);
            }
            self.blk.extend_from_slice(&term[shared..]);
            let stored_flags = info.flags
                & !(SIFT_TERM_POS2 | SIFT_TERM_BMW128 | SIFT_TERM_POS64 | SIFT_TERM_FMT11);
            self.blk.push(stored_flags | ((info.df.min(15) as u8) << 4));
            if info.df >= 15 {
                put_varint(&mut self.blk, u64::from(info.df - 15));
            }
            self.blk.push(info.max_bound);
        } else {
            self.blk.push(shared as u8);
            self.blk.push(suffix as u8);
            self.blk.extend_from_slice(&term[shared..]);
            put_varint(&mut self.blk, u64::from(info.df));
            self.blk.push(info.flags);
            self.blk.push(info.max_bound);
        }
        if inl {
            let k0 = info.inline_keys[0];
            let k1 = info.inline_keys[1];
            if self.packed {
                let p0 = dict_pack_key(k0);
                put_varint(&mut self.blk, p0);
                if info.df > 1 {
                    put_varint(&mut self.blk, dict_pack_key(k1) - p0);
                }
            } else {
                put_varint(&mut self.blk, k0);
                if info.df > 1 {
                    put_varint(&mut self.blk, k1 - k0);
                }
            }
            if (info.flags & SIFT_TERM_ALL_TF1) == 0 {
                self.blk
                    .extend_from_slice(&info.inline_tf[..info.df as usize]);
            }
            if (info.flags & SIFT_TERM_POS) != 0 {
                put_varint(&mut self.blk, info.pos_len);
                self.blk.extend_from_slice(&info.inline_pos);
            }
        } else {
            put_varint(&mut self.blk, info.post_len);
            put_varint(&mut self.blk, info.post_len - info.codec_len);
            if (info.flags & SIFT_TERM_ALL_TF1) == 0 {
                put_varint(&mut self.blk, u64::from(info.nnib));
            }
            if (info.flags & SIFT_TERM_POS) != 0 {
                put_varint(&mut self.blk, info.pos_len);
            }
        }
    }

    /// Appends one term in strictly ascending byte order (`sift_dict_add`).
    pub fn add(&mut self, term: &[u8], info: &TermInfo) -> Result<(), SiftError> {
        if term.is_empty() || term.len() > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::InvalidParam {
                msg: format!("dictionary term length {} out of range", term.len()),
            });
        }
        if self.has_prev && term <= self.prev.as_slice() {
            return Err(SiftError::Invariant {
                msg: "dictionary terms must arrive in strictly ascending byte order".to_owned(),
            });
        }
        let inl = (info.flags & SIFT_TERM_INLINE) != 0;
        if !inl && info.post_off != align4(self.post_end) {
            return Err(SiftError::Invariant {
                msg: format!(
                    "term blob at {}, expected {}",
                    info.post_off,
                    align4(self.post_end)
                ),
            });
        }
        let mut shared = 0usize;
        if self.nblk == 0 {
            let pfx = prefix8(term);
            if (self.nidx as usize).is_multiple_of(SIFT_DICT_ROOT_FANOUT) {
                self.root.push(pfx);
            }
            let entry = DictIdxEntry {
                prefix: pfx,
                block_off: self.dict_len,
                slot_base: self.nslots,
            };
            if self.fmt64 {
                self.idx_spool.write(&entry.to_bytes_64())?;
            } else {
                self.idx_spool.write(&entry.to_bytes_32())?;
            }
            self.nidx += 1;
            self.blk_post = align4(self.post_end);
        } else {
            let lim = term.len().min(self.prev.len());
            while shared < lim && term[shared] == self.prev[shared] {
                shared += 1;
            }
        }
        self.put_entry(term, shared, info);
        if let Some(fst) = &mut self.fst {
            fst.add(term, self.nidx - 1)?;
        }
        if !inl {
            self.post_end = info.post_off + info.post_len;
        }
        self.prev.clear();
        self.prev.extend_from_slice(term);
        self.has_prev = true;
        self.nterms += 1;
        if !inl {
            self.nslots += 1;
        }
        self.nblk += 1;
        if self.nblk == SIFT_DICT_BLOCK {
            self.flush_block()?;
        }
        Ok(())
    }

    /// Writes `DICT`, `DICTIDX`, root array, and Format 2.1 `FST1` trailer into `sw`.
    pub fn finish<S: PageSink>(
        mut self,
        sw: &mut StreamWriter<'_, S>,
    ) -> Result<DictSections, SiftError> {
        self.flush_block()?;
        let dict_off = sw.tell();
        let dict_len = self.dict_len;
        sw.write_spool(&mut self.dict_spool)?;

        let idx_off = sw.tell();
        let ent_sz = if self.fmt64 {
            DictIdxEntry::WIRE_SIZE_64
        } else {
            DictIdxEntry::WIRE_SIZE_32
        };
        let idx_len = self.nidx * (ent_sz as u64);
        sw.write_spool(&mut self.idx_spool)?;

        let root_off = sw.tell();
        let root_n = self.root.len() as u32;
        for &r in &self.root {
            sw.write(&r.to_le_bytes())?;
        }

        if self.fmt64 {
            if let Some(fst_builder) = self.fst.take() {
                if fst_builder.estimated_bytes() <= dict_len {
                    let (hdr, payload) = fst_builder.finish();
                    sw.write(&hdr.to_le_bytes())?;
                    sw.write(&payload)?;
                } else {
                    let empty = FstHeader {
                        magic: SIFT_FST_MAGIC,
                        version: SIFT_FST_VERSION,
                        fst_bytes: 0,
                    };
                    sw.write(&empty.to_le_bytes())?;
                }
            } else {
                let empty = FstHeader {
                    magic: SIFT_FST_MAGIC,
                    version: SIFT_FST_VERSION,
                    fst_bytes: 0,
                };
                sw.write(&empty.to_le_bytes())?;
            }
        }

        Ok(DictSections {
            nterms: self.nterms,
            dict_off,
            dict_len,
            idx_off,
            idx_len,
            root_off,
            root_n,
            nslots: self.nslots,
        })
    }
}
