//! Term dictionary reader (`SiftDict`), matching `src/bm25/dict/dict.c`.

use sift_host::{Host, SiftError, check_interrupts};

use crate::SIFT_MAX_TERM_BYTES;
use crate::dict::fst::{Fst, FstHeader, SIFT_FST_HEADER_SIZE, SIFT_FST_MAGIC, SIFT_FST_VERSION};
use crate::dict::{
    DictIdxEntry, DictSections, SIFT_DICT_BLOCK, SIFT_DICT_PACKED, SIFT_DICT_POS2,
    SIFT_DICT_ROOT_FANOUT, SIFT_INLINE_MAX, SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_FMT11,
    SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_POS2, SIFT_TERM_POS64, TermInfo, dict_unpack_key,
    prefix8,
};
use crate::stream::StreamReader;
use crate::varint::{align4, get_varint64_n};

/// Decoded entries of a single front-coded dictionary block.
#[derive(Clone, Debug)]
struct DecodedBlock {
    entries: Vec<(Vec<u8>, TermInfo)>,
    byte_len: usize,
    end_slot: u32,
}

/// Term dictionary reader (`SiftDict`) backed by [`StreamReader`].
#[derive(Clone, Debug)]
pub struct DictMeta {
    pub dict_off: u64,
    pub dict_len: u64,
    pub idx_off: u64,
    pub nblocks: u64,
    pub nterms: u64,
    pub root: Vec<u64>,
    pub fmt64: bool,
    pub fmt11: bool,
    pub track_slots: bool,
    pub fst: Option<Fst>,
}

impl DictMeta {
    pub fn open<H: Host>(
        sr: &mut StreamReader<'_, H>,
        sections: &DictSections,
        fmt64: bool,
        fmt11: bool,
        track_slots: bool,
    ) -> Result<Self, SiftError> {
        let ent_sz = if fmt64 {
            DictIdxEntry::WIRE_SIZE_64 as u64
        } else {
            DictIdxEntry::WIRE_SIZE_32 as u64
        };
        let nblocks = sections.idx_len / ent_sz;
        let expected_blocks = sections.nterms.div_ceil(SIFT_DICT_BLOCK as u64);
        let expected_root = nblocks.div_ceil(SIFT_DICT_ROOT_FANOUT as u64) as u32;
        if !sections.idx_len.is_multiple_of(ent_sz)
            || sections.idx_off != sections.dict_off + sections.dict_len
            || sections.root_off != sections.idx_off + sections.idx_len
            || sections.root_n != expected_root
            || nblocks != expected_blocks
        {
            return Err(SiftError::CorruptIndex {
                msg: "dictionary sections are inconsistent".to_owned(),
                detail: String::new(),
            });
        }
        let root_bytes = sr.read_vec(sections.root_off, (sections.root_n as usize) * 8)?;
        let mut root = Vec::with_capacity(sections.root_n as usize);
        for ch in root_bytes.chunks_exact(8) {
            root.push(u64::from_le_bytes([
                ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7],
            ]));
        }
        let mut fst = None;
        if fmt64 {
            let after = sections.root_off + (sections.root_n as u64) * 8;
            let cap = sr.stream_capacity();
            if after + (SIFT_FST_HEADER_SIZE as u64) <= cap {
                let mut fbuf = [0u8; SIFT_FST_HEADER_SIZE];
                if sr.read_exact(after, &mut fbuf).is_ok() {
                    let fhdr = FstHeader::from_le_bytes(fbuf);
                    if fhdr.magic == SIFT_FST_MAGIC
                        && fhdr.version == SIFT_FST_VERSION
                        && fhdr.fst_bytes >= 8
                        && after + (SIFT_FST_HEADER_SIZE as u64) + fhdr.fst_bytes <= cap
                    {
                        fst = Some(Fst::open_stream(
                            sr,
                            after + (SIFT_FST_HEADER_SIZE as u64),
                            fhdr.fst_bytes as usize,
                        )?);
                    }
                }
            }
        }
        Ok(Self {
            dict_off: sections.dict_off,
            dict_len: sections.dict_len,
            idx_off: sections.idx_off,
            nblocks,
            nterms: sections.nterms,
            root,
            fmt64,
            fmt11,
            track_slots,
            fst,
        })
    }

    fn read_idx<H: Host>(
        &self,
        sr: &mut StreamReader<'_, H>,
        b: u64,
    ) -> Result<DictIdxEntry, SiftError> {
        if self.fmt64 {
            let mut raw = [0u8; 24];
            sr.read_exact(self.idx_off + b * 24, &mut raw)?;
            Ok(DictIdxEntry::from_bytes_64(raw))
        } else {
            let mut raw = [0u8; 16];
            sr.read_exact(self.idx_off + b * 16, &mut raw)?;
            Ok(DictIdxEntry::from_bytes_32(raw))
        }
    }

    fn decode_block<H: Host>(
        &self,
        sr: &mut StreamReader<'_, H>,
        off: u64,
        slot_base: u32,
        count_slots: bool,
    ) -> Result<DecodedBlock, SiftError> {
        if off + 3 > self.dict_len {
            return Err(SiftError::CorruptIndex {
                msg: format!("dict block at {off} lies past dict end {}", self.dict_len),
                detail: String::new(),
            });
        }
        let mut lbuf = [0u8; 2];
        sr.read_exact(self.dict_off + off, &mut lbuf)?;
        let len = usize::from(u16::from_le_bytes(lbuf));
        if len < 4 || off + (len as u64) > self.dict_len {
            return Err(SiftError::CorruptIndex {
                msg: format!("dict block at {off} has invalid length {len}"),
                detail: String::new(),
            });
        }
        let buf = sr.read_vec(self.dict_off + off, len)?;
        let left = usize::from(buf[2] & !(SIFT_DICT_PACKED | SIFT_DICT_POS2));
        let packed = (buf[2] & SIFT_DICT_PACKED) != 0;
        let pos2 = (buf[2] & SIFT_DICT_POS2) != 0;
        if !(1..=SIFT_DICT_BLOCK).contains(&left) {
            return Err(SiftError::CorruptIndex {
                msg: format!("dict block at {off} holds {left} terms"),
                detail: String::new(),
            });
        }
        let (mut post, vused) =
            get_varint64_n(&buf[3..]).ok_or_else(|| SiftError::CorruptIndex {
                msg: "truncated post_base varint in dictionary block".to_owned(),
                detail: String::new(),
            })?;
        let mut p = 3 + vused;
        let mut slot = slot_base;
        let mut term = Vec::with_capacity(64);
        let mut entries = Vec::with_capacity(left);

        for _ in 0..left {
            if buf.len().saturating_sub(p) < 2 {
                return Err(SiftError::CorruptIndex {
                    msg: "truncated dictionary entry".to_owned(),
                    detail: String::new(),
                });
            }
            let (shared, suffix) = if packed {
                let b0 = buf[p];
                p += 1;
                let mut sh = usize::from(b0 & 15);
                let mut sf = usize::from(b0 >> 4) + 1;
                if sh == 15 {
                    if p >= buf.len() {
                        return Err(SiftError::CorruptIndex {
                            msg: "truncated packed shared prefix".to_owned(),
                            detail: String::new(),
                        });
                    }
                    sh = usize::from(buf[p]);
                    p += 1;
                }
                if sf == 16 {
                    if p >= buf.len() {
                        return Err(SiftError::CorruptIndex {
                            msg: "truncated packed suffix len".to_owned(),
                            detail: String::new(),
                        });
                    }
                    sf = usize::from(buf[p]) + 1;
                    p += 1;
                }
                (sh, sf)
            } else {
                let sh = usize::from(buf[p]);
                let sf = usize::from(buf[p + 1]);
                p += 2;
                (sh, sf)
            };
            if shared > term.len()
                || shared + suffix > SIFT_MAX_TERM_BYTES
                || suffix == 0
                || buf.len().saturating_sub(p) < suffix + 2
            {
                return Err(SiftError::CorruptIndex {
                    msg: "corrupt front-coded term lengths in dictionary".to_owned(),
                    detail: String::new(),
                });
            }
            term.truncate(shared);
            term.extend_from_slice(&buf[p..p + suffix]);
            p += suffix;

            let mut info = TermInfo::default();
            if packed {
                let b = buf[p];
                p += 1;
                info.flags = b & 15;
                info.df = u32::from(b >> 4);
                if info.df == 15 {
                    let (extra, u) =
                        get_varint64_n(&buf[p..]).ok_or_else(|| SiftError::CorruptIndex {
                            msg: "truncated packed df".to_owned(),
                            detail: String::new(),
                        })?;
                    p += u;
                    let extra32 = u32::try_from(extra).map_err(|_| SiftError::CorruptIndex {
                        msg: "dictionary df past u32".to_owned(),
                        detail: String::new(),
                    })?;
                    info.df =
                        info.df
                            .checked_add(extra32)
                            .ok_or_else(|| SiftError::CorruptIndex {
                                msg: "dictionary df overflow".to_owned(),
                                detail: String::new(),
                            })?;
                }
                if info.df == 0 || p >= buf.len() {
                    return Err(SiftError::CorruptIndex {
                        msg: "truncated packed dictionary entry".to_owned(),
                        detail: String::new(),
                    });
                }
                info.max_bound = buf[p];
                p += 1;
            } else {
                info.df = read_varint_u32(
                    &buf,
                    &mut p,
                    "truncated dictionary df",
                    "dictionary df past u32",
                )?;
                if info.df == 0 || buf.len().saturating_sub(p) < 2 {
                    return Err(SiftError::CorruptIndex {
                        msg: "truncated dictionary entry".to_owned(),
                        detail: String::new(),
                    });
                }
                info.flags = buf[p];
                info.max_bound = buf[p + 1];
                p += 2;
            }

            if (info.flags & SIFT_TERM_INLINE) != 0 {
                if info.df < 1 || (info.df as usize) > SIFT_INLINE_MAX {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("invalid inline term df {}", info.df),
                        detail: String::new(),
                    });
                }
                let (first, u) =
                    get_varint64_n(&buf[p..]).ok_or_else(|| SiftError::CorruptIndex {
                        msg: "truncated inline key0".to_owned(),
                        detail: String::new(),
                    })?;
                p += u;
                info.inline_keys[0] = if packed {
                    dict_unpack_key(first)
                } else {
                    first
                };
                if info.df > 1 {
                    let (delta, u2) =
                        get_varint64_n(&buf[p..]).ok_or_else(|| SiftError::CorruptIndex {
                            msg: "truncated inline key1".to_owned(),
                            detail: String::new(),
                        })?;
                    p += u2;
                    info.inline_keys[1] = if packed {
                        dict_unpack_key(first + delta)
                    } else {
                        info.inline_keys[0] + delta
                    };
                }
                if (info.flags & SIFT_TERM_ALL_TF1) != 0 {
                    for tf in &mut info.inline_tf[..info.df as usize] {
                        *tf = 1;
                    }
                } else {
                    if buf.len().saturating_sub(p) < info.df as usize {
                        return Err(SiftError::CorruptIndex {
                            msg: "truncated inline tf bytes".to_owned(),
                            detail: String::new(),
                        });
                    }
                    info.inline_tf[..info.df as usize]
                        .copy_from_slice(&buf[p..p + info.df as usize]);
                    p += info.df as usize;
                }
                if (info.flags & SIFT_TERM_POS) != 0 {
                    let (plen, u) =
                        get_varint64_n(&buf[p..]).ok_or_else(|| SiftError::CorruptIndex {
                            msg: "truncated inline pos_len".to_owned(),
                            detail: String::new(),
                        })?;
                    p += u;
                    if plen == 0 || (buf.len().saturating_sub(p) as u64) < plen {
                        return Err(SiftError::CorruptIndex {
                            msg: "truncated inline positions".to_owned(),
                            detail: String::new(),
                        });
                    }
                    info.pos_len = plen;
                    info.inline_pos = buf[p..p + plen as usize].to_vec();
                    p += plen as usize;
                }
                info.ldf = info.df;
                info.slot = -1;
            } else {
                let (plen, u1) =
                    get_varint64_n(&buf[p..]).ok_or_else(|| SiftError::CorruptIndex {
                        msg: "truncated post_len".to_owned(),
                        detail: String::new(),
                    })?;
                p += u1;
                if !self.fmt64 && plen > u64::from(u32::MAX) {
                    return Err(SiftError::CorruptIndex {
                        msg: "post_len past u32 in 32-bit segment".to_owned(),
                        detail: String::new(),
                    });
                }
                info.post_len = plen;
                let (side, u2) =
                    get_varint64_n(&buf[p..]).ok_or_else(|| SiftError::CorruptIndex {
                        msg: "truncated sidecar length".to_owned(),
                        detail: String::new(),
                    })?;
                p += u2;
                if side > plen {
                    return Err(SiftError::CorruptIndex {
                        msg: "sidecar exceeds post_len".to_owned(),
                        detail: String::new(),
                    });
                }
                info.codec_len = plen - side;
                if (info.flags & SIFT_TERM_ALL_TF1) == 0 {
                    info.nnib = read_varint_u32(&buf, &mut p, "truncated nnib", "nnib past u32")?;
                }
                if (info.flags & SIFT_TERM_POS) != 0 {
                    let (pos_len, u4) =
                        get_varint64_n(&buf[p..]).ok_or_else(|| SiftError::CorruptIndex {
                            msg: "truncated pos_len".to_owned(),
                            detail: String::new(),
                        })?;
                    p += u4;
                    if pos_len == 0 || pos_len > info.post_len - info.codec_len {
                        return Err(SiftError::CorruptIndex {
                            msg: "invalid pos_len in dictionary".to_owned(),
                            detail: String::new(),
                        });
                    }
                    info.pos_len = pos_len;
                    if pos2 {
                        info.flags |= SIFT_TERM_POS2;
                    }
                    if self.fmt64 {
                        info.flags |= SIFT_TERM_POS64;
                    }
                }
                if self.fmt64 && info.df >= 128 {
                    info.flags |= SIFT_TERM_BMW128;
                }
                if self.fmt11 {
                    info.flags |= SIFT_TERM_FMT11;
                }
                info.post_off = align4(post);
                post = info.post_off + info.post_len;
                info.ldf = info.df;
                info.slot = if count_slots { slot as i32 } else { -1 };
                if count_slots {
                    slot += 1;
                }
            }
            entries.push((term.clone(), info));
        }

        if p != buf.len() {
            return Err(SiftError::CorruptIndex {
                msg: format!("dictionary block has {} trailing bytes", buf.len() - p),
                detail: String::new(),
            });
        }
        Ok(DecodedBlock {
            entries,
            byte_len: len,
            end_slot: slot,
        })
    }

    /// Finds the last block whose first term is `<= term`, or `None` if `term` precedes all terms.
    fn find_block<H: Host>(
        &self,
        sr: &mut StreamReader<'_, H>,
        term: &[u8],
    ) -> Result<Option<u64>, SiftError> {
        if self.nblocks == 0 {
            return Ok(None);
        }
        let p = prefix8(term);
        let nroot = self.root.len();
        let lo = self.root.partition_point(|&rp| rp < p);
        let rlo = lo.saturating_sub(1);
        let mut rhi = lo;
        while rhi < nroot && self.root[rhi] == p {
            rhi += 1;
        }
        if rhi == 0 {
            return Ok(None);
        }
        let mut blo = (rlo * SIFT_DICT_ROOT_FANOUT) as u64;
        let bhi = ((rhi * SIFT_DICT_ROOT_FANOUT) as u64).min(self.nblocks);

        // Binary search DICTIDX in [blo, bhi) for first block with prefix >= p
        let mut l = blo;
        let mut h = bhi;
        while l < h {
            let mid = l + (h - l) / 2;
            if self.read_idx(sr, mid)?.prefix < p {
                l = mid + 1;
            } else {
                h = mid;
            }
        }
        blo = l.saturating_sub(1);
        let mut run_hi = l;
        while run_hi < self.nblocks && self.read_idx(sr, run_hi)?.prefix == p {
            run_hi += 1;
        }
        let mut bl = l;
        let mut bh = run_hi;
        while bl < bh {
            let mid = bl + (bh - bl) / 2;
            let e = self.read_idx(sr, mid)?;
            let blk = self.decode_block(sr, e.block_off, 0, false)?;
            if blk.entries[0].0.as_slice() > term {
                bh = mid;
            } else {
                bl = mid + 1;
            }
        }
        if bl > l {
            blo = bl - 1;
        }
        if blo == 0 && l == 0 && bl == 0 {
            return Ok(None);
        }
        Ok(Some(blo))
    }

    /// Exact dictionary lookup (`sift_dict_lookup`). Uses FST when present for O(len) block hit.
    pub fn lookup<H: Host>(
        &self,
        sr: &mut StreamReader<'_, H>,
        term: &[u8],
    ) -> Result<Option<TermInfo>, SiftError> {
        let blk_id = if let Some(ref fst) = self.fst {
            match fst.lookup(term) {
                Some(b) if b < self.nblocks => Some(b),
                _ => return Ok(None),
            }
        } else {
            self.find_block(sr, term)?
        };
        let Some(b) = blk_id else {
            return Ok(None);
        };
        let e = self.read_idx(sr, b)?;
        let blk = self.decode_block(sr, e.block_off, e.slot_base, self.track_slots)?;
        for (t, info) in blk.entries {
            match t.as_slice().cmp(term) {
                std::cmp::Ordering::Equal => return Ok(Some(info)),
                std::cmp::Ordering::Greater => return Ok(None),
                std::cmp::Ordering::Less => {}
            }
        }
        Ok(None)
    }

    /// Visits all terms in `[lo, hi)` in byte order (`sift_dict_scan`).
    pub fn scan<H: Host, F>(
        &self,
        sr: &mut StreamReader<'_, H>,
        lo: Option<&[u8]>,
        hi: Option<&[u8]>,
        mut visit: F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(&[u8], &TermInfo) -> Result<bool, SiftError>,
    {
        if self.nblocks == 0 {
            return Ok(());
        }
        let start_blk = match lo {
            Some(l) => self.find_block(sr, l)?.unwrap_or(0),
            None => 0,
        };
        let e = self.read_idx(sr, start_blk)?;
        let mut off = e.block_off;
        let mut slot = e.slot_base;
        while off < self.dict_len {
            check_interrupts(sr.host())?;
            let blk = self.decode_block(sr, off, slot, true)?;
            off += blk.byte_len as u64;
            slot = blk.end_slot;
            for (term, info) in &blk.entries {
                if let Some(l) = lo
                    && term.as_slice() < l
                {
                    continue;
                }
                if let Some(h) = hi
                    && term.as_slice() >= h
                {
                    return Ok(());
                }
                if !visit(term, info)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Visits matching terms inside specific block IDs returned by the `FST1` automaton.
    pub fn scan_blocks<H: Host, F>(
        &self,
        sr: &mut StreamReader<'_, H>,
        blocks: &[u64],
        mut visit: F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(&[u8], &TermInfo) -> Result<bool, SiftError>,
    {
        for &b in blocks {
            if b >= self.nblocks {
                continue;
            }
            check_interrupts(sr.host())?;
            let e = self.read_idx(sr, b)?;
            let blk = self.decode_block(sr, e.block_off, e.slot_base, true)?;
            for (term, info) in &blk.entries {
                if !visit(term, info)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

fn read_varint_u32(
    buf: &[u8],
    p: &mut usize,
    trunc_msg: &str,
    range_msg: &str,
) -> Result<u32, SiftError> {
    let (v, u) = get_varint64_n(&buf[*p..]).ok_or_else(|| SiftError::CorruptIndex {
        msg: trunc_msg.to_owned(),
        detail: String::new(),
    })?;
    *p += u;
    u32::try_from(v).map_err(|_| SiftError::CorruptIndex {
        msg: range_msg.to_owned(),
        detail: String::new(),
    })
}
