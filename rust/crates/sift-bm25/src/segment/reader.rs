//! Immutable BM25 segment reader (`FMT1..FMT11`) backed by `H: sift_host::Host`:
//! `DOCMAP` + `expand_dl`, `FDL2` field lengths, `DICT` + `FST1`, `PostingCursor`,
//! liveness (`FMT1` rankbits + `FMT2+` `live2`), `delete_key`, and persisted `BND2`
//! dirty-block bound tightening.
//!
//! Mirrors `src/bm25/segment/segment.c`, `src/bm25/liveness.c`, and `src/bm25/livebounds.c`.

use sift_abi::align::align8_u64;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use std::collections::HashSet;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{Host, RelHandle, SiftError, check_interrupts};

use crate::analyze::field_term_index;
use crate::bitmap::{
    SiftTid, chunk_check, chunk_count, chunk_offsets, chunk_pagemask, chunk_width, grp_tids,
    tid_blk, tid_gid, tid_off,
};
use crate::dict::{DictMeta, DictSections, SIFT_TERM_INLINE, TermInfo};
use crate::posting::{PostingCursor, ScoreRef, bound_u8};
use crate::segment::live::{
    Live2BoundEntry, LiveHeader, LiveRunDesc, SIFT_LIVE2_BOUNDS_MAX, apply_live_bounds,
    read_live2_bounds, read_live2_header, read_live2_region, write_live2_bounds,
};
use crate::segment::{
    DocChunk, DocSbRef, FieldDlRef, FieldDlTrailer, SIFT_ATTR_HAS_FIELDDL, SIFT_ATTR_ZONES,
    SIFT_DL_CODE_SHIFT, SIFT_FIELDDL_MAGIC, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP,
    SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEGFMT_ATTR, SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDDL,
    SIFT_SEGFMT_FMT11, SIFT_SEGFMT_LIVEROWS, SegHeaderData, SiftSegEntry, check_segment_format,
    dl_row_bytes, expand_dl,
};
use crate::stream::{PageSink, SIFT_PAGE_DATA_OFFSET, SiftPageType, StreamReader, page_check};
use crate::varint::align4;
use crate::{SIFT_BLK_PAGES, SIFT_BLK_SHIFT, SIFT_BLKS_PER_SB, SIFT_MAX_FIELDS, SIFT_SB_PAGES};

/// Opened immutable BM25 segment backed by `H: sift_host::Host` (`SiftSegment`).
#[derive(Debug)]
pub struct SegmentReader<'a, H: Host> {
    host: &'a H,
    rel: RelHandle,
    pub entry: SiftSegEntry,
    pub fmt: u8,
    pub hdr: SegHeaderData,
    pub sr: StreamReader<'a, H>,
    pub dict: DictMeta,
    sbdir: Vec<DocSbRef>,
    rank_base: Vec<u64>,
    recs_end: u64,
    field_trailer: Option<FieldDlTrailer>,
    field_dir: Vec<FieldDlRef>,
    live_bounds: Vec<Live2BoundEntry>,
    live_bounds_loaded: bool,
}

impl<'a, H: Host> SegmentReader<'a, H> {
    /// Opens and validates an immutable segment (`sift_seg_open`).
    /// Rejects formats above `SIFT_BM25_SEGFMT_MAX` (11) with `SiftError::Unsupported`.
    pub fn open(host: &'a H, rel: RelHandle, entry: SiftSegEntry) -> Result<Self, SiftError> {
        if entry.kind != SIFT_SEG_IMMUTABLE {
            return Err(SiftError::CorruptIndex {
                msg: "segment directory entry is not immutable".to_owned(),
                detail: String::new(),
            });
        }
        let fmt = check_segment_format(entry.format)?;
        let mut hpage = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, entry.header_blk, &mut hpage)?;
        let used = page_check(&hpage, SiftPageType::SegHeader, entry.seg_gen)?;
        let hdr = SegHeaderData::deserialize(
            &hpage[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + used],
        )?;
        if hdr.seg_gen != entry.seg_gen
            || hdr.ndocs != entry.ndocs
            || hdr.sum_dl != entry.sum_dl
            || hdr.ndocs == 0
            || hdr.sb_lo != entry.sb_lo
            || hdr.sb_hi != entry.sb_hi
            || hdr.sb_lo > hdr.sb_hi
            || hdr.live_npages == 0
        {
            return Err(SiftError::CorruptIndex {
                msg: "segment header does not match directory entry".to_owned(),
                detail: String::new(),
            });
        }

        let mut sr = StreamReader::new(host, rel, entry.seg_gen, hdr.extents.clone());
        let docmap = hdr.sections[SIFT_SEC_DOCMAP];
        let post = hdr.sections[SIFT_SEC_POSTINGS];
        let dict_s = hdr.sections[SIFT_SEC_DICT];
        let idx_s = hdr.sections[SIFT_SEC_DICTIDX];
        if docmap.off != 0
            || docmap.len < 4
            || post.off != docmap.len
            || dict_s.off != post.off + post.len
            || hdr.dictroot_off + u64::from(hdr.dictroot_n) * 8 > sr.stream_capacity()
        {
            return Err(SiftError::CorruptIndex {
                msg: "segment sections do not tile the stream".to_owned(),
                detail: String::new(),
            });
        }

        let dict_sections = DictSections {
            nterms: hdr.nterms,
            dict_off: dict_s.off,
            dict_len: dict_s.len,
            idx_off: idx_s.off,
            idx_len: idx_s.len,
            root_off: hdr.dictroot_off,
            root_n: hdr.dictroot_n,
            nslots: 0,
        };
        let dict = DictMeta::open(
            &mut sr,
            &dict_sections,
            fmt >= SIFT_SEGFMT_F21,
            fmt >= SIFT_SEGFMT_FMT11,
            fmt >= SIFT_SEGFMT_LIVEROWS && (entry.flags & SIFT_SEG_DIRTY) != 0,
        )?;

        // Parse DOCMAP directory & optional FDL2 trailer
        let nsb = sr.read_u32(docmap.off + docmap.len - 4)?;
        if nsb == 0
            || u64::from(nsb) * (DocSbRef::WIRE_SIZE as u64) + 4 > docmap.len
            || nsb > hdr.sb_hi - hdr.sb_lo + 1
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("invalid DOCMAP nsb {nsb}"),
                detail: String::new(),
            });
        }

        let mut field_trailer = None;
        let mut field_dir = Vec::new();
        let (dir_off, recs_end) = if fmt >= SIFT_SEGFMT_ATTR {
            if docmap.len < 16 {
                return Err(SiftError::CorruptIndex {
                    msg: "DOCMAP missing attribute/field trailer".to_owned(),
                    detail: String::new(),
                });
            }
            let tail = sr.read_vec(docmap.off + docmap.len - 16, 16)?;
            let recs_end = u64::from_le_bytes([
                tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7],
            ]);
            let colflags = u32::from_le_bytes([tail[8], tail[9], tail[10], tail[11]]);
            let azones = (colflags & SIFT_ATTR_ZONES) != 0;
            let has_fielddl = (SIFT_SEGFMT_FIELDDL..SIFT_SEGFMT_F21).contains(&fmt)
                || (fmt >= SIFT_SEGFMT_F21 && (colflags & SIFT_ATTR_HAS_FIELDDL) != 0);
            let ncols = colflags & !(SIFT_ATTR_ZONES | SIFT_ATTR_HAS_FIELDDL);
            let mut extra = 16u64;
            if has_fielddl {
                let ft_raw = sr.read_vec(
                    docmap.off + docmap.len - 16 - (FieldDlTrailer::WIRE_SIZE as u64),
                    FieldDlTrailer::WIRE_SIZE,
                )?;
                let mut farr = [0u8; 272];
                farr.copy_from_slice(&ft_raw);
                let ft = FieldDlTrailer::from_le_bytes(farr);
                if ft.magic != SIFT_FIELDDL_MAGIC
                    || ft.nfields == 0
                    || (ft.nfields as usize) > SIFT_MAX_FIELDS
                {
                    return Err(SiftError::CorruptIndex {
                        msg: "invalid FDL2 field length trailer".to_owned(),
                        detail: String::new(),
                    });
                }
                let fdir_count = (nsb as usize) * (ft.nfields as usize);
                let fdir_len = (fdir_count as u64) * (FieldDlRef::WIRE_SIZE as u64);
                let fdir_raw = sr.read_vec(ft.fdir_off, fdir_len as usize)?;
                field_dir.reserve(fdir_count);
                for ch in fdir_raw.chunks_exact(FieldDlRef::WIRE_SIZE) {
                    let mut rarr = [0u8; 16];
                    rarr.copy_from_slice(ch);
                    field_dir.push(FieldDlRef::from_le_bytes(rarr));
                }
                extra += (FieldDlTrailer::WIRE_SIZE as u64) + fdir_len;
                field_trailer = Some(ft);
            }
            let attr_ent_sz = if azones { 40u64 } else { 16u64 };
            let adir_len = u64::from(nsb) * u64::from(ncols) * attr_ent_sz;
            let dir_off = docmap.off + docmap.len
                - extra
                - adir_len
                - u64::from(nsb) * (DocSbRef::WIRE_SIZE as u64);
            (dir_off, recs_end)
        } else {
            let dir_off =
                docmap.off + docmap.len - 4 - u64::from(nsb) * (DocSbRef::WIRE_SIZE as u64);
            (dir_off, dir_off)
        };

        let dir_raw = sr.read_vec(dir_off, (nsb as usize) * DocSbRef::WIRE_SIZE)?;
        let mut sbdir = Vec::with_capacity(nsb as usize);
        let mut rank_base = Vec::with_capacity(nsb as usize);
        let mut rank = 0u64;
        for ch in dir_raw.chunks_exact(DocSbRef::WIRE_SIZE) {
            let mut rarr = [0u8; 16];
            rarr.copy_from_slice(ch);
            let r = DocSbRef::from_le_bytes(rarr);
            sbdir.push(r);
            rank_base.push(rank);
            rank += u64::from(r.ndocs);
        }
        if rank != hdr.ndocs {
            return Err(SiftError::CorruptIndex {
                msg: format!("DOCMAP doc count {rank} != header ndocs {}", hdr.ndocs),
                detail: String::new(),
            });
        }

        Ok(Self {
            host,
            rel,
            entry,
            fmt,
            hdr,
            sr,
            dict,
            sbdir,
            rank_base,
            recs_end,
            field_trailer,
            field_dir,
            live_bounds: Vec::new(),
            live_bounds_loaded: false,
        })
    }

    pub fn live_run(&self) -> LiveRunDesc {
        LiveRunDesc {
            seg_gen: self.entry.seg_gen,
            first_blk: self.hdr.live_first,
            npages: self.hdr.live_npages,
            nsb: self.hdr.sb_hi - self.hdr.sb_lo + 1,
            nbits: self.hdr.ndocs,
        }
    }

    pub fn nsb(&self) -> usize {
        self.sbdir.len()
    }

    pub fn nfields(&self) -> usize {
        self.field_trailer.map_or(0, |ft| ft.nfields as usize)
    }

    pub fn field_avgdl_ref(&self, field_0based: usize) -> f32 {
        let Some(ft) = self.field_trailer else {
            return 0.0;
        };
        if field_0based >= ft.nfields as usize || self.hdr.ndocs == 0 {
            return 0.0;
        }
        (ft.sum_dl[field_0based] as f64 / self.hdr.ndocs as f64) as f32
    }

    /// Returns `(live_ndocs, live_sum_dl)` accounting for deleted documents.
    pub fn live_totals(&self) -> Result<(u64, u64), SiftError> {
        if (self.entry.flags & SIFT_SEG_DIRTY) == 0 {
            return Ok((self.hdr.ndocs, self.hdr.sum_dl));
        }
        let run = self.live_run();
        if self.fmt >= SIFT_SEGFMT_LIVEROWS {
            let h = read_live2_header(&run, self.host, self.rel)?;
            Ok((
                self.hdr.ndocs.saturating_sub(u64::from(h.ndead)),
                self.hdr.sum_dl.saturating_sub(h.dead_dl),
            ))
        } else {
            let raw = run.read_bytes(self.host, self.rel, 0, LiveHeader::WIRE_SIZE)?;
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&raw);
            let lh = LiveHeader::from_le_bytes(arr);
            Ok((
                self.hdr.ndocs.saturating_sub(u64::from(lh.ndead)),
                self.hdr.sum_dl,
            ))
        }
    }

    /// Returns whether superblock `sb` has any deleted documents.
    pub fn sb_is_dirty(&self, sb: u32) -> Result<bool, SiftError> {
        if (self.entry.flags & SIFT_SEG_DIRTY) == 0 || sb < self.hdr.sb_lo || sb > self.hdr.sb_hi {
            return Ok(false);
        }
        let idx = (sb - self.hdr.sb_lo) as usize;
        let run = self.live_run();
        let dirty_off = if self.fmt >= SIFT_SEGFMT_LIVEROWS {
            read_live2_header(&run, self.host, self.rel)?.dirty_start()
        } else {
            LiveHeader::WIRE_SIZE as u64
        };
        let b = run.read_bytes(self.host, self.rel, dirty_off + (idx / 8) as u64, 1)?;
        Ok(((b[0] >> (idx % 8)) & 1) != 0)
    }

    /// Loads one superblock from `DOCMAP` by directory index `i`.
    pub fn load_sb_index(&mut self, i: usize) -> Result<DocChunk, SiftError> {
        check_interrupts(self.host)?;
        let r = self.sbdir[i];
        let next_off = if i + 1 < self.sbdir.len() {
            self.sbdir[i + 1].off
        } else {
            self.recs_end
        };
        let len = (next_off - r.off) as usize;
        let rec = self.sr.read_vec(r.off, len)?;
        if rec.len() < 8 {
            return Err(SiftError::CorruptIndex {
                msg: format!("DOCMAP record of SB {} too short", r.sb),
                detail: String::new(),
            });
        }
        let h0 = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
        let h1 = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]) as usize;
        let dlcode = (h0 >> SIFT_DL_CODE_SHIFT) as u8;
        let ndocs = h0 & ((1u32 << SIFT_DL_CODE_SHIFT) - 1);
        if ndocs != r.ndocs || 8 + h1 > rec.len() || h1 < 4 || dlcode > 2 {
            return Err(SiftError::CorruptIndex {
                msg: format!("DOCMAP record header mismatch in SB {}", r.sb),
                detail: String::new(),
            });
        }
        let chunk = &rec[8..8 + h1];
        if chunk_count(chunk) != ndocs {
            return Err(SiftError::CorruptIndex {
                msg: format!("DOCMAP chunk count mismatch in SB {}", r.sb),
                detail: String::new(),
            });
        }
        chunk_check(chunk)?;
        let pagemask = chunk_pagemask(chunk);
        let np: usize = pagemask.iter().map(|w| w.count_ones() as usize).sum();
        let mut om_flat = vec![0u64; np * SIFT_OFFMASK_WORDS];
        let all = [u64::MAX; 4];
        let decoded_np = chunk_offsets(chunk, &all, &mut om_flat);
        if decoded_np != np {
            return Err(SiftError::CorruptIndex {
                msg: format!("DOCMAP page count mismatch in SB {}", r.sb),
                detail: String::new(),
            });
        }
        let nwmax = chunk_width(chunk).div_ceil(8);
        let mut row_pos = align4((8 + h1) as u64) as usize;
        let mut page_offsets = Vec::with_capacity(np);
        let mut page_dls = Vec::with_capacity(np);
        let mut page_map = [None; SIFT_SB_PAGES];
        let mut k = 0usize;
        for (p, map_slot) in page_map.iter_mut().enumerate() {
            if ((pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let mut om = [0u64; SIFT_OFFMASK_WORDS];
            om.copy_from_slice(&om_flat[k * SIFT_OFFMASK_WORDS..(k + 1) * SIFT_OFFMASK_WORDS]);
            let mut maxoff = 0usize;
            for wd in (0..nwmax).rev() {
                if om[wd] != 0 {
                    maxoff = wd * 64 + (64 - om[wd].leading_zeros() as usize);
                    break;
                }
            }
            let rbytes = dl_row_bytes(dlcode, maxoff);
            if row_pos + rbytes > rec.len() {
                return Err(SiftError::CorruptIndex {
                    msg: format!("DOCMAP dl row overrun in SB {}", r.sb),
                    detail: String::new(),
                });
            }
            let dls = expand_dl(&rec[row_pos..row_pos + rbytes], maxoff, dlcode);
            row_pos += rbytes;
            page_offsets.push(om);
            page_dls.push(dls);
            *map_slot = Some(k);
            k += 1;
        }
        let dirty = self.sb_is_dirty(r.sb)?;
        Ok(DocChunk {
            sb: r.sb,
            ndocs: r.ndocs,
            pagemask,
            rank_base: self.rank_base[i],
            dirty,
            page_offsets,
            page_dls,
            page_map,
        })
    }

    /// Loads superblock `sb` from `DOCMAP` if present.
    pub fn load_sb(&mut self, sb: u32) -> Result<Option<DocChunk>, SiftError> {
        match self.sbdir.binary_search_by_key(&sb, |r| r.sb) {
            Ok(i) => self.load_sb_index(i).map(Some),
            Err(_) => Ok(None),
        }
    }

    /// Loads per-field `dl` rows for `field_0based` of superblock `sb`.
    pub fn load_sb_field_dls(
        &mut self,
        dc: &DocChunk,
        field_0based: usize,
    ) -> Result<Vec<Vec<u16>>, SiftError> {
        let nf = self.nfields();
        if field_0based >= nf {
            return Ok(dc.page_dls.iter().map(|r| vec![0u16; r.len()]).collect());
        }
        let Ok(sb_i) = self.sbdir.binary_search_by_key(&dc.sb, |r| r.sb) else {
            return Ok(Vec::new());
        };
        let fref = self.field_dir[sb_i * nf + field_0based];
        if fref.len == 0 {
            return Ok(dc.page_dls.iter().map(|r| vec![0u16; r.len()]).collect());
        }
        let raw = self.sr.read_vec(fref.off, fref.len as usize)?;
        let mut pos = 0usize;
        let mut out = Vec::with_capacity(dc.page_dls.len());
        for drow in &dc.page_dls {
            let rbytes = dl_row_bytes(fref.dlcode, drow.len());
            out.push(expand_dl(&raw[pos..pos + rbytes], drow.len(), fref.dlcode));
            pos += rbytes;
        }
        Ok(out)
    }

    /// Returns the set of live offsets (`[u64; 8]` per present page) for `dc`.
    pub fn sb_live_offsets(
        &self,
        dc: &DocChunk,
    ) -> Result<Vec<[u64; SIFT_OFFMASK_WORDS]>, SiftError> {
        if !dc.dirty {
            return Ok(dc.page_offsets.clone());
        }
        let run = self.live_run();
        if self.fmt >= SIFT_SEGFMT_LIVEROWS {
            let h = read_live2_header(&run, self.host, self.rel)?;
            let Some((_, grp)) =
                read_live2_region(&run, &h, self.host, self.rel, self.hdr.sb_lo, dc.sb)?
            else {
                return Ok(vec![[0u64; SIFT_OFFMASK_WORDS]; dc.page_offsets.len()]);
            };
            let mut out = Vec::with_capacity(dc.page_offsets.len());
            let mut r = 0usize;
            for p in 0..SIFT_SB_PAGES {
                if dc.page_map[p].is_none() {
                    continue;
                }
                let mut row = [0u64; SIFT_OFFMASK_WORDS];
                if ((grp.pages[p / 64] >> (p % 64)) & 1) != 0 {
                    let bytes = &grp.off[r * grp.w..(r + 1) * grp.w];
                    for (wi, ch) in bytes.chunks_exact(8).enumerate() {
                        row[wi] = u64::from_le_bytes([
                            ch[0], ch[1], ch[2], ch[3], ch[4], ch[5], ch[6], ch[7],
                        ]);
                    }
                    r += 1;
                }
                out.push(row);
            }
            return Ok(out);
        }

        // Format 1: rank-order liveness bits
        let bit_start = align8_u64((LiveHeader::WIRE_SIZE as u64) + u64::from(run.nsb).div_ceil(8));
        let rank0 = dc.rank_base;
        let sh = (rank0 % 8) as usize;
        let nbytes = (sh + dc.ndocs as usize).div_ceil(8);
        let raw = run.read_bytes(self.host, self.rel, bit_start + rank0 / 8, nbytes)?;
        let mut out = vec![[0u64; SIFT_OFFMASK_WORDS]; dc.page_offsets.len()];
        let mut r_in_sb = 0usize;
        for (pi, om) in dc.page_offsets.iter().enumerate() {
            for (wi, &word) in om.iter().enumerate() {
                let mut m = word;
                while m != 0 {
                    let bit_in_word = m.trailing_zeros();
                    let bit_idx = sh + r_in_sb;
                    if ((raw[bit_idx / 8] >> (bit_idx % 8)) & 1) != 0 {
                        out[pi][wi] |= 1u64 << bit_in_word;
                    }
                    r_in_sb += 1;
                    m &= m - 1;
                }
            }
        }
        Ok(out)
    }

    /// Returns whether `key` is currently live in this segment (`sift_seg_key_live`).
    pub fn key_is_live(&mut self, key: SiftTid) -> Result<bool, SiftError> {
        let sb = tid_gid(key);
        if !self.sb_is_dirty(sb)? {
            return Ok(true);
        }
        let Some(dc) = self.load_sb(sb)? else {
            return Ok(true);
        };
        let page = (tid_blk(key) as usize) & (SIFT_SB_PAGES - 1);
        let Some(pi) = dc.page_map[page] else {
            return Ok(true);
        };
        let off0 = (tid_off(key) as usize).saturating_sub(1);
        let live = self.sb_live_offsets(&dc)?;
        Ok(((live[pi][off0 / 64] >> (off0 % 64)) & 1) != 0)
    }

    /// Looks up a term in the dictionary (`sift_seg_lookup`).
    pub fn lookup(&mut self, term: &[u8]) -> Result<Option<TermInfo>, SiftError> {
        let Some(mut info) = self.dict.lookup(&mut self.sr, term)? else {
            return Ok(None);
        };
        if self.fmt >= SIFT_SEGFMT_LIVEROWS
            && (self.entry.flags & SIFT_SEG_DIRTY) != 0
            && info.slot >= 0
        {
            let run = self.live_run();
            let h = read_live2_header(&run, self.host, self.rel)?;
            if (info.slot as u32) < h.nslots {
                let raw = run.read_bytes(
                    self.host,
                    self.rel,
                    h.tbl_off + u64::from(info.slot as u32) * 4,
                    4,
                )?;
                let dead = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                info.ldf = info.df.saturating_sub(dead);
            }
        }
        Ok(Some(info))
    }

    /// Opens a posting cursor for `info`.
    pub fn open_postings(
        &mut self,
        info: &TermInfo,
        verify: bool,
    ) -> Result<PostingCursor, SiftError> {
        PostingCursor::open_stream(&mut self.sr, info, verify)
    }

    /// Deletes one document `key` in place (`sift_seg_delete_key`), updating the LIVE / LIVE2
    /// pages via `sink` and setting `SIFT_SEG_DIRTY` on `self.entry.flags`. Returns `true`
    /// if the document existed and was live.
    pub fn delete_key<S: PageSink>(
        &mut self,
        sink: &mut S,
        key: SiftTid,
    ) -> Result<bool, SiftError> {
        let sb = tid_gid(key);
        let Some(dc) = self.load_sb(sb)? else {
            return Ok(false);
        };
        let page = (tid_blk(key) as usize) & (SIFT_SB_PAGES - 1);
        let Some(pi) = dc.page_map[page] else {
            return Ok(false);
        };
        let off = tid_off(key) as usize;
        let off0 = off - 1;
        if ((dc.page_offsets[pi][off0 / 64] >> (off0 % 64)) & 1) == 0 {
            return Ok(false);
        }
        let dl = dc.page_dls[pi][off0];
        let run = self.live_run();
        let sbidx = (sb - self.hdr.sb_lo) as usize;

        if self.fmt >= SIFT_SEGFMT_LIVEROWS {
            let mut h = read_live2_header(&run, self.host, self.rel)?;
            let Some((reg_start, mut grp)) =
                read_live2_region(&run, &h, self.host, self.rel, self.hdr.sb_lo, sb)?
            else {
                return Ok(false);
            };
            if ((grp.pages[page / 64] >> (page % 64)) & 1) == 0 {
                return Ok(false);
            }
            let mut r = 0usize;
            for p in 0..page {
                if ((grp.pages[p / 64] >> (p % 64)) & 1) != 0 {
                    r += 1;
                }
            }
            let byte_idx = r * grp.w + (off0 / 8);
            let mask = 1u8 << (off0 % 8);
            if (grp.off[byte_idx] & mask) == 0 {
                return Ok(false);
            }
            grp.off[byte_idx] &= !mask;
            let row_off = reg_start + 8 + 32 + (byte_idx as u64);
            run.write_bytes(self.host, self.rel, sink, row_off, &[grp.off[byte_idx]])?;

            // Mark dirty SB bit
            let dirty_byte_off = h.dirty_start() + (sbidx / 8) as u64;
            let mut db = run.read_bytes(self.host, self.rel, dirty_byte_off, 1)?;
            db[0] |= 1u8 << (sbidx % 8);
            run.write_bytes(self.host, self.rel, sink, dirty_byte_off, &db)?;

            // Update header counts
            h.ndead += 1;
            h.dead_dl += u64::from(dl);
            run.write_bytes(self.host, self.rel, sink, 0, &h.to_le_bytes())?;
        } else {
            let mut raw_lh = run.read_bytes(self.host, self.rel, 0, LiveHeader::WIRE_SIZE)?;
            let mut larr = [0u8; 8];
            larr.copy_from_slice(&raw_lh);
            let mut lh = LiveHeader::from_le_bytes(larr);

            // Compute rank of `key` within `dc`
            let mut r_in_sb = 0u64;
            for p_idx in 0..pi {
                for &w in &dc.page_offsets[p_idx] {
                    r_in_sb += u64::from(w.count_ones());
                }
            }
            for w_idx in 0..(off0 / 64) {
                r_in_sb += u64::from(dc.page_offsets[pi][w_idx].count_ones());
            }
            let bit_mask = (1u64 << (off0 % 64)) - 1;
            r_in_sb += u64::from((dc.page_offsets[pi][off0 / 64] & bit_mask).count_ones());
            let rank = dc.rank_base + r_in_sb;

            let bit_start =
                align8_u64((LiveHeader::WIRE_SIZE as u64) + u64::from(run.nsb).div_ceil(8));
            let b_off = bit_start + rank / 8;
            let mut b = run.read_bytes(self.host, self.rel, b_off, 1)?;
            let mask = 1u8 << (rank % 8);
            if (b[0] & mask) == 0 {
                return Ok(false);
            }
            b[0] &= !mask;
            run.write_bytes(self.host, self.rel, sink, b_off, &b)?;

            let dirty_off = (LiveHeader::WIRE_SIZE as u64) + (sbidx / 8) as u64;
            let mut db = run.read_bytes(self.host, self.rel, dirty_off, 1)?;
            db[0] |= 1u8 << (sbidx % 8);
            run.write_bytes(self.host, self.rel, sink, dirty_off, &db)?;

            lh.ndead += 1;
            raw_lh.copy_from_slice(&lh.to_le_bytes());
            run.write_bytes(self.host, self.rel, sink, 0, &raw_lh)?;
        }

        self.entry.flags |= SIFT_SEG_DIRTY;
        self.live_bounds_loaded = false;
        Ok(true)
    }

    /// Loads persisted `BND2` dirty-block bound overrides (with torn-write fallback).
    pub fn ensure_live_bounds(&mut self) -> Result<&[Live2BoundEntry], SiftError> {
        if self.live_bounds_loaded {
            return Ok(&self.live_bounds);
        }
        self.live_bounds.clear();
        if self.fmt >= SIFT_SEGFMT_LIVEROWS && (self.entry.flags & SIFT_SEG_DIRTY) != 0 {
            let run = self.live_run();
            let h = read_live2_header(&run, self.host, self.rel)?;
            let (_, entries) = read_live2_bounds(&run, &h, self.host, self.rel)?;
            self.live_bounds = entries;
        }
        self.live_bounds_loaded = true;
        Ok(&self.live_bounds)
    }

    /// Applies persisted `BND2` bounds to `disk[0..16]`, returning tightened bounds if overridden.
    pub fn apply_live_bounds(
        &mut self,
        post_off: u64,
        sb: u32,
        disk: &[u8; SIFT_BLKS_PER_SB],
    ) -> Result<Option<[u8; SIFT_BLKS_PER_SB]>, SiftError> {
        let entries = self.ensure_live_bounds()?;
        Ok(apply_live_bounds(entries, post_off, sb, disk))
    }

    /// Recomputes and persists tightened `BND2` dirty-block bounds into `live2`
    /// (`sift_seg_refresh_bounds` in `src/bm25/livebounds.c`). Returns the number of
    /// override entries written.
    pub fn refresh_bounds<S: PageSink>(
        &mut self,
        sink: &mut S,
        score_ref: ScoreRef,
    ) -> Result<usize, SiftError> {
        if self.fmt < SIFT_SEGFMT_LIVEROWS {
            return Ok(0);
        }
        let run = self.live_run();
        let h = read_live2_header(&run, self.host, self.rel)?;
        let (Some(bh), _) = read_live2_bounds(&run, &h, self.host, self.rel)? else {
            return Ok(0);
        };
        if bh.ndead == h.ndead {
            return Ok(bh.nentries as usize);
        }

        // Collect all dirty SBs and their dead keys
        let mut dirty_sbs: Vec<(u32, DocChunk, Vec<[u64; SIFT_OFFMASK_WORDS]>, u16)> = Vec::new();
        for i in 0..self.sbdir.len() {
            let sb = self.sbdir[i].sb;
            if !self.sb_is_dirty(sb)? {
                continue;
            }
            let dc = self.load_sb_index(i)?;
            let live = self.sb_live_offsets(&dc)?;
            let mut dirty_blks = 0u16;
            for p in 0..SIFT_SB_PAGES {
                let Some(pi) = dc.page_map[p] else { continue };
                if (0..SIFT_OFFMASK_WORDS).any(|w| (dc.page_offsets[pi][w] & !live[pi][w]) != 0) {
                    dirty_blks |= 1u16 << (p >> SIFT_BLK_SHIFT);
                }
            }
            if dirty_blks != 0 {
                dirty_sbs.push((sb, dc, live, dirty_blks));
            }
        }

        let mut all_terms: Vec<(Vec<u8>, TermInfo)> = Vec::new();
        self.dict.scan(&mut self.sr, None, None, |term, info| {
            if (info.flags & SIFT_TERM_INLINE) == 0 && info.df > 0 {
                all_terms.push((term.to_vec(), info.clone()));
            }
            Ok(true)
        })?;

        let nfields = self.nfields();
        let mut cands: Vec<(u64, Live2BoundEntry)> = Vec::new();

        for (term, info) in &all_terms {
            check_interrupts(self.host)?;
            let field = term.first().and_then(|&b| field_term_index(b, nfields));
            let avgdl = match field {
                Some(f) => {
                    let a = self.field_avgdl_ref(f);
                    if a > 0.0 { a } else { 1.0 }
                }
                None => {
                    if self.hdr.avgdl_ref > 0.0 {
                        self.hdr.avgdl_ref
                    } else {
                        1.0
                    }
                }
            };
            let mut pc = self.open_postings(info, false)?;
            let gbounds = pc.bounds();
            let mut gb_idx = 0usize;

            for (sb, dc, live_om, dirty_blks) in &dirty_sbs {
                while gb_idx < gbounds.len() && gbounds[gb_idx].gid < *sb {
                    gb_idx += 1;
                }
                if gb_idx >= gbounds.len() || gbounds[gb_idx].gid != *sb {
                    continue;
                }
                let disk = gbounds[gb_idx].blk_bound;
                let Some(grp) = pc.seek(*sb)?.cloned() else {
                    continue;
                };
                if grp.gid != *sb {
                    continue;
                }
                let mut grp_tids_vec = Vec::new();
                grp_tids(&grp, None, &mut grp_tids_vec);
                let tfs = pc.decode_group_tfs(gb_idx, grp.base as usize, grp_tids_vec.len())?;
                let field_dls = match field {
                    Some(f) => Some(self.load_sb_field_dls(dc, f)?),
                    None => None,
                };

                let mut eff = disk;
                let mut changed = false;
                let mut drop_sum = 0u32;

                for (b, eff_slot) in eff.iter_mut().enumerate().take(SIFT_BLKS_PER_SB) {
                    if ((*dirty_blks >> b) & 1) == 0 || *eff_slot == 0 {
                        continue;
                    }
                    let pg_lo = b * SIFT_BLK_PAGES;
                    let pg_hi = pg_lo + SIFT_BLK_PAGES;
                    let mut new_max = 0u8;
                    for (idx, &t) in grp_tids_vec.iter().enumerate() {
                        let pg = (tid_blk(t) as usize) & (SIFT_SB_PAGES - 1);
                        if pg < pg_lo || pg >= pg_hi {
                            continue;
                        }
                        let Some(pi) = dc.page_map[pg] else { continue };
                        let off0 = (tid_off(t) as usize) - 1;
                        if ((live_om[pi][off0 / 64] >> (off0 % 64)) & 1) == 0 {
                            continue;
                        }
                        let dl = match &field_dls {
                            Some(fdls) => fdls[pi].get(off0).copied().unwrap_or(0),
                            None => dc.page_dls[pi].get(off0).copied().unwrap_or(0),
                        };
                        let q = bound_u8(
                            score_ref.k1,
                            score_ref.b,
                            avgdl,
                            u32::from(tfs[idx]),
                            u32::from(dl),
                        );
                        if q > new_max {
                            new_max = q;
                        }
                    }
                    if new_max < *eff_slot {
                        drop_sum += u32::from(*eff_slot - new_max);
                        *eff_slot = new_max;
                        changed = true;
                    }
                }
                if changed {
                    cands.push((
                        u64::from(info.df) * u64::from(drop_sum),
                        Live2BoundEntry {
                            post_off: info.post_off,
                            sb: *sb,
                            pad: 0,
                            blk: eff,
                        },
                    ));
                }
            }
        }

        let max_cap = bh.cap.min(SIFT_LIVE2_BOUNDS_MAX) as usize;
        cands.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        cands.truncate(max_cap);
        let mut entries: Vec<Live2BoundEntry> = cands.into_iter().map(|(_, e)| e).collect();
        entries.sort();
        write_live2_bounds(&run, &h, self.host, self.rel, sink, &entries, h.ndead)?;
        self.live_bounds = entries;
        self.live_bounds_loaded = true;
        Ok(self.live_bounds.len())
    }

    /// Streams all live documents `(key, dl, field_dls)` in ascending key order (used by merge).
    pub fn collect_live_docs(&mut self) -> Result<Vec<(SiftTid, u16, Vec<u16>)>, SiftError> {
        let nf = self.nfields();
        let mut out = Vec::new();
        for i in 0..self.sbdir.len() {
            let dc = self.load_sb_index(i)?;
            let live = self.sb_live_offsets(&dc)?;
            let mut fdls_all = Vec::with_capacity(nf);
            for f in 0..nf {
                fdls_all.push(self.load_sb_field_dls(&dc, f)?);
            }
            for p in 0..SIFT_SB_PAGES {
                let Some(pi) = dc.page_map[p] else { continue };
                let blk = (dc.sb << crate::SIFT_SB_SHIFT) | (p as u32);
                for (wi, &word) in live[pi].iter().enumerate() {
                    let mut m = word;
                    while m != 0 {
                        let off0 = wi * 64 + m.trailing_zeros() as usize;
                        let key = crate::bitmap::sift_tid(blk, (off0 + 1) as u16);
                        let dl = dc.page_dls[pi][off0];
                        let fdl: Vec<u16> = (0..nf)
                            .map(|f| fdls_all[f][pi].get(off0).copied().unwrap_or(0))
                            .collect();
                        out.push((key, dl, fdl));
                        m &= m - 1;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Collects the set of live keys in this segment (helper for merge/verify).
    pub fn live_key_set(&mut self) -> Result<HashSet<SiftTid>, SiftError> {
        Ok(self
            .collect_live_docs()?
            .into_iter()
            .map(|(k, _, _)| k)
            .collect())
    }
}
