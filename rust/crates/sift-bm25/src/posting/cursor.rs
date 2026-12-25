//! Term posting cursor (`SiftPostingCursor`), matching `src/bm25/posting/posting.c`.

use sift_host::{Host, SiftError};

use crate::SIFT_BLKS_PER_SB;
use crate::bitmap::{
    BitmapCursor, SIFT_BLOB_GROUPED, SIFT_BLOB_LIST, SIFT_F_POFF64, SIFT_LIST_OB_MAX, SiftGrp,
    blob_kind, blob_n, check_blob, grouped_table_bytes, tid_gid,
};
use crate::dict::{
    SIFT_INLINE_MAX, SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_FMT11, SIFT_TERM_INLINE,
    SIFT_TERM_POS, SIFT_TERM_POS2, SIFT_TERM_POS64, SIFT_TERM_SPARSE, TermInfo,
};
use crate::posting::posblk::{PosBlk, SIFT_POS_EVERY, SIFT_POS_SHIFT, pos_decode_record, pos_skip};
use crate::posting::{
    GroupBounds, SIFT_BMW128_SHIFT, SIFT_GS_ALL_TF1, SIFT_GS_BLKBOUND, SIFT_POST_WINDOW,
    SiftBmw128, SiftGroupScore, SiftGroupedSideHdr, SiftListRestart, SiftTfCkpt, SiftWinDirEnt,
    TfPos, bmw128_count, list_restart_count, tf_decode,
};
use crate::stream::StreamReader;
use crate::varint::align4;

/// Decoded posting cursor over one term of one segment (`SiftPostingCursor`).
#[derive(Clone, Debug)]
pub struct PostingCursor {
    pub info: TermInfo,
    pub cursor: BitmapCursor,
    pub gs: Vec<SiftGroupScore>,
    pub windir: Vec<SiftWinDirEnt>,
    pub blk_rows: Vec<[u8; SIFT_BLKS_PER_SB]>,
    pub row_idx_for_group: Vec<Option<usize>>,
    pub tf_ckpts: Vec<SiftTfCkpt>,
    pub list_restarts: Vec<SiftListRestart>,
    pub bmw: Vec<SiftBmw128>,
    pub l1: Vec<u8>,
    pub nib: Vec<u8>,
    pub esc: Vec<u8>,
    pub pos_ckpts: Vec<u64>,
    pub pos_recs: Vec<u8>,
    group_gids: Vec<u32>,
}

impl PostingCursor {
    /// Opens a posting cursor from a [`StreamReader`] + [`TermInfo`].
    pub fn open_stream<H: Host>(
        sr: &mut StreamReader<'_, H>,
        info: &TermInfo,
        verify: bool,
    ) -> Result<Self, SiftError> {
        if (info.flags & SIFT_TERM_INLINE) != 0 {
            return Self::open_blob(info, None, verify);
        }
        let full = sr.read_vec(info.post_off, info.post_len as usize)?;
        Self::open_blob(info, Some(&full), verify)
    }

    /// Opens a posting cursor over an in-memory term blob (including optional trailing position stream).
    pub fn open_blob(
        info: &TermInfo,
        full_blob: Option<&[u8]>,
        verify: bool,
    ) -> Result<Self, SiftError> {
        let corrupt = |m: &str| {
            Err(SiftError::CorruptIndex {
                msg: format!("term blob at {}: {m}", info.post_off),
                detail: String::new(),
            })
        };

        if (info.flags & SIFT_TERM_INLINE) != 0 {
            let df = info.df as usize;
            if df == 0 || df > SIFT_INLINE_MAX {
                return corrupt("invalid inline df");
            }
            let tids = info.inline_keys[..df].to_vec();
            let mut gids = Vec::new();
            for &t in &tids {
                let g = tid_gid(t);
                if gids.last().copied() != Some(g) {
                    gids.push(g);
                }
            }
            return Ok(Self {
                info: info.clone(),
                cursor: BitmapCursor::from_tids(tids),
                gs: Vec::new(),
                windir: Vec::new(),
                blk_rows: Vec::new(),
                row_idx_for_group: Vec::new(),
                tf_ckpts: Vec::new(),
                list_restarts: Vec::new(),
                bmw: Vec::new(),
                l1: Vec::new(),
                nib: Vec::new(),
                esc: Vec::new(),
                pos_ckpts: Vec::new(),
                pos_recs: info.inline_pos.clone(),
                group_gids: gids,
            });
        }

        let Some(full) = full_blob else {
            return corrupt("missing non-inline blob bytes");
        };
        let pos_len = if (info.flags & SIFT_TERM_POS) != 0 {
            info.pos_len as usize
        } else {
            0
        };
        if pos_len > full.len() || (info.post_len as usize) != full.len() {
            return corrupt("post_len/pos_len mismatch");
        }
        let blob_len = full.len() - pos_len;
        let blob = &full[..blob_len];
        let clen = info.codec_len as usize;
        if clen > blob_len || clen < 4 {
            return corrupt("invalid codec_len");
        }
        let is_sparse = (info.flags & SIFT_TERM_SPARSE) != 0;
        let expected_kind = if is_sparse {
            SIFT_BLOB_LIST
        } else {
            SIFT_BLOB_GROUPED
        };
        if blob_kind(blob) != expected_kind || blob_n(blob)? != info.df {
            return corrupt("blob kind or df mismatch");
        }
        if is_sparse && blob[1] > SIFT_LIST_OB_MAX {
            return corrupt("LIST ob out of range");
        }
        if verify {
            check_blob(&blob[..clen])?;
        }

        let mut gs = Vec::new();
        let mut windir = Vec::new();
        let mut blk_rows = Vec::new();
        let mut row_idx_for_group = Vec::new();
        let mut tf_ckpts = Vec::new();
        let mut list_restarts = Vec::new();
        let mut bmw = Vec::new();
        let mut l1 = Vec::new();
        let mut nib = Vec::new();
        let mut esc = Vec::new();
        let mut group_gids = Vec::new();

        if !is_sparse {
            let p64 = ((blob[0] >> 4) & SIFT_F_POFF64) != 0;
            let ng = u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]) as usize;
            if clen < grouped_table_bytes(ng as u32, p64) {
                return corrupt("GROUPED tables overrun codec_len");
            }
            group_gids.reserve(ng);
            for g in 0..ng {
                let o = 12 + 4 * g;
                let k = u32::from_le_bytes([blob[o], blob[o + 1], blob[o + 2], blob[o + 3]]);
                group_gids.push(k >> 8);
            }
        }

        if blob_len > clen {
            let mut p = align4(clen as u64) as usize;
            if p > blob_len {
                return corrupt("sidecar offset past blob_len");
            }
            if !is_sparse {
                let ng = group_gids.len();
                let mut nrows_hdr = None;
                let mut ntf_ckpts = 0usize;
                if (info.flags & SIFT_TERM_FMT11) != 0 {
                    let nwin = ng.div_ceil(SIFT_POST_WINDOW);
                    if blob_len - p
                        < SiftGroupedSideHdr::WIRE_SIZE + nwin * SiftWinDirEnt::WIRE_SIZE
                    {
                        return corrupt("truncated FMT11 grouped sidecar header");
                    }
                    let mut hb = [0u8; 8];
                    hb.copy_from_slice(&blob[p..p + 8]);
                    let shdr = SiftGroupedSideHdr::from_le_bytes(hb);
                    p += 8;
                    if (shdr.total_rows as usize) > ng || (shdr.total_tf_ckpts as usize) > ng {
                        return corrupt("FMT11 sidecar counts exceed ng");
                    }
                    nrows_hdr = Some(shdr.total_rows as usize);
                    ntf_ckpts = shdr.total_tf_ckpts as usize;
                    for _ in 0..nwin {
                        let mut wb = [0u8; 8];
                        wb.copy_from_slice(&blob[p..p + 8]);
                        windir.push(SiftWinDirEnt::from_le_bytes(wb));
                        p += 8;
                    }
                }
                if blob_len - p < ng * SiftGroupScore::WIRE_SIZE {
                    return corrupt("truncated SiftGroupScore array");
                }
                gs.reserve(ng);
                row_idx_for_group.reserve(ng);
                let mut nrows_cnt = 0usize;
                for _ in 0..ng {
                    let mut gb = [0u8; 12];
                    gb.copy_from_slice(&blob[p..p + 12]);
                    let entry = SiftGroupScore::from_le_bytes(gb);
                    p += 12;
                    if (entry.flags & SIFT_GS_BLKBOUND) != 0 {
                        row_idx_for_group.push(Some(nrows_cnt));
                        nrows_cnt += 1;
                    } else {
                        row_idx_for_group.push(None);
                    }
                    gs.push(entry);
                }
                if let Some(expected) = nrows_hdr
                    && nrows_cnt != expected
                {
                    return corrupt("FMT11 blk_bound row count mismatch");
                }
                let blk_bytes = nrows_cnt * SIFT_BLKS_PER_SB;
                if blob_len - p < blk_bytes {
                    return corrupt("truncated blk_bound rows");
                }
                for r in 0..nrows_cnt {
                    let mut row = [0u8; SIFT_BLKS_PER_SB];
                    row.copy_from_slice(
                        &blob[p + r * SIFT_BLKS_PER_SB..p + (r + 1) * SIFT_BLKS_PER_SB],
                    );
                    blk_rows.push(row);
                }
                p += blk_bytes;
                if ntf_ckpts > 0 {
                    tf_ckpts = decode_fixed_entries(
                        blob,
                        &mut p,
                        ntf_ckpts,
                        SiftTfCkpt::from_le_bytes,
                        "truncated FMT11 SiftTfCkpt array",
                    )?;
                }
            } else if (info.flags & SIFT_TERM_FMT11) != 0 {
                let nlr = list_restart_count(info.df);
                if nlr > 0 {
                    list_restarts = decode_fixed_entries(
                        blob,
                        &mut p,
                        nlr,
                        SiftListRestart::from_le_bytes,
                        "truncated FMT11 SiftListRestart array",
                    )?;
                }
            }

            if (info.flags & SIFT_TERM_BMW128) != 0 {
                let nbmw = bmw128_count(info.df);
                bmw = decode_fixed_entries(
                    blob,
                    &mut p,
                    nbmw,
                    SiftBmw128::from_le_bytes,
                    "truncated SiftBmw128 array",
                )?;
            }

            if (info.flags & SIFT_TERM_ALL_TF1) == 0 {
                let l1_bytes = (info.df as usize).div_ceil(8);
                let nib_bytes = (info.nnib as usize).div_ceil(2);
                if info.nnib == 0 || blob_len - p < l1_bytes + nib_bytes {
                    return corrupt("truncated TF stream");
                }
                l1 = blob[p..p + l1_bytes].to_vec();
                nib = blob[p + l1_bytes..p + l1_bytes + nib_bytes].to_vec();
                esc = blob[p + l1_bytes + nib_bytes..blob_len].to_vec();
            }
        } else if !is_sparse
            || (info.flags & SIFT_TERM_ALL_TF1) == 0
            || (info.flags & SIFT_TERM_BMW128) != 0
            || ((info.flags & SIFT_TERM_FMT11) != 0 && list_restart_count(info.df) > 0)
        {
            return corrupt("missing required posting sidecar");
        }

        let mut pos_ckpts = Vec::new();
        let mut pos_recs = Vec::new();
        if pos_len > 0 {
            let pslice = &full[blob_len..];
            let nck = (info.df as usize).div_ceil(SIFT_POS_EVERY);
            let ck_sz = if (info.flags & SIFT_TERM_POS64) != 0 {
                8usize
            } else {
                4usize
            };
            if nck * ck_sz > pslice.len() {
                return corrupt("truncated position checkpoints");
            }
            pos_ckpts.reserve(nck);
            for i in 0..nck {
                let v = if ck_sz == 8 {
                    let o = i * 8;
                    u64::from_le_bytes([
                        pslice[o],
                        pslice[o + 1],
                        pslice[o + 2],
                        pslice[o + 3],
                        pslice[o + 4],
                        pslice[o + 5],
                        pslice[o + 6],
                        pslice[o + 7],
                    ])
                } else {
                    let o = i * 4;
                    u64::from(u32::from_le_bytes([
                        pslice[o],
                        pslice[o + 1],
                        pslice[o + 2],
                        pslice[o + 3],
                    ]))
                };
                pos_ckpts.push(v);
            }
            pos_recs = pslice[nck * ck_sz..].to_vec();
        }

        let mut cursor = BitmapCursor::from_blob(&blob[..clen])?;
        if is_sparse {
            // Collect distinct gids for bounds view
            let mut clone = cursor.clone();
            while let Some(g) = clone.next_group()? {
                group_gids.push(g.gid);
            }
            cursor.rewind();
        }

        Ok(Self {
            info: info.clone(),
            cursor,
            gs,
            windir,
            blk_rows,
            row_idx_for_group,
            tf_ckpts,
            list_restarts,
            bmw,
            l1,
            nib,
            esc,
            pos_ckpts,
            pos_recs,
            group_gids,
        })
    }

    pub fn rewind(&mut self) {
        self.cursor.rewind();
    }

    pub fn seek(&mut self, gid: u32) -> Result<Option<&SiftGrp>, SiftError> {
        self.cursor.seek(gid)
    }

    pub fn next_group(&mut self) -> Result<Option<&SiftGrp>, SiftError> {
        self.cursor.next_group()
    }

    pub fn has_bmw128(&self) -> bool {
        !self.bmw.is_empty()
    }

    pub fn has_positions(&self) -> bool {
        (self.info.flags & SIFT_TERM_POS) != 0 && self.info.pos_len > 0
    }

    /// Evaluates the exact `SiftBmw128` upper bound over posting ranks `[rank_lo, rank_hi)`
    /// matching `sift_post_bmw128_ub` and `bmw128_ub_scalar` bit-for-bit.
    pub fn bmw128_ub(
        &self,
        rank_lo: u32,
        rank_hi: u32,
        k1: f32,
        b: f32,
        avgdl: f32,
        w_scale: f32,
    ) -> Option<f32> {
        if self.bmw.is_empty() || rank_lo >= rank_hi || rank_lo >= self.info.df {
            return None;
        }
        let rhi = rank_hi.min(self.info.df);
        let blo = (rank_lo >> SIFT_BMW128_SHIFT) as usize;
        let bhi = (((rhi - 1) >> SIFT_BMW128_SHIFT) as usize).min(self.bmw.len() - 1);
        let k1_1mb = k1 * (1.0 - b);
        let k1_b_inv = if avgdl > 0.0 { (k1 * b) / avgdl } else { 0.0 };
        let mut best = 0.0f32;
        for entry in &self.bmw[blo..=bhi] {
            let tf = f32::from(entry.max_tf);
            let denom = tf + k1_1mb + k1_b_inv * f32::from(entry.min_dl);
            let s = if denom > 0.0 {
                (w_scale * tf) / denom
            } else {
                w_scale
            };
            if s > best {
                best = s;
            }
        }
        Some(if best > 0.0 {
            best * (1.0 + 1e-5_f32)
        } else {
            0.0
        })
    }

    /// Returns per-superblock upper bounds (`sift_post_bounds`).
    pub fn bounds(&self) -> Vec<GroupBounds> {
        if !self.gs.is_empty() {
            let mut out = Vec::with_capacity(self.gs.len());
            for (gi, g) in self.gs.iter().enumerate() {
                let mut bb = [g.bound; SIFT_BLKS_PER_SB];
                if let Some(ri) = self.row_idx_for_group[gi] {
                    bb = self.blk_rows[ri];
                } else if (self.info.flags & SIFT_TERM_FMT11) != 0 && g.blk_mask != 0 {
                    for (b, slot) in bb.iter_mut().enumerate() {
                        if ((g.blk_mask >> b) & 1) == 0 {
                            *slot = 0;
                        }
                    }
                }
                out.push(GroupBounds {
                    gid: self.group_gids[gi],
                    bound: g.bound,
                    blk_bound: bb,
                });
            }
            return out;
        }
        self.group_gids
            .iter()
            .map(|&gid| GroupBounds {
                gid,
                bound: self.info.max_bound,
                blk_bound: [self.info.max_bound; SIFT_BLKS_PER_SB],
            })
            .collect()
    }

    /// Decodes all TF values for posting ranks `[rank_base, rank_base + count)`.
    pub fn decode_tfs(&self, rank_base: usize, count: usize) -> Result<Vec<u8>, SiftError> {
        if (self.info.flags & SIFT_TERM_INLINE) != 0 {
            let end = (rank_base + count).min(self.info.df as usize);
            return Ok(self.info.inline_tf[rank_base..end].to_vec());
        }
        if (self.info.flags & SIFT_TERM_ALL_TF1) != 0 {
            return Ok(vec![1u8; count]);
        }
        let mut pos = TfPos::default();
        // Fast-forward to `rank_base` via L1/nibble/escape counts.
        if rank_base > 0 {
            let mut skip = Vec::new();
            tf_decode(
                &self.l1, &self.nib, &self.esc, &mut pos, rank_base, &mut skip,
            )?;
        }
        let mut out = Vec::with_capacity(count);
        tf_decode(&self.l1, &self.nib, &self.esc, &mut pos, count, &mut out)?;
        Ok(out)
    }

    /// Decodes all TF values for the group at `group_idx` (`SiftGroupScore` fast path).
    pub fn decode_group_tfs(
        &self,
        group_idx: usize,
        rank_base: usize,
        count: usize,
    ) -> Result<Vec<u8>, SiftError> {
        if (self.info.flags & SIFT_TERM_ALL_TF1) != 0 {
            return Ok(vec![1u8; count]);
        }
        if let Some(gs) = self.gs.get(group_idx) {
            if (gs.flags & SIFT_GS_ALL_TF1) != 0 {
                return Ok(vec![1u8; count]);
            }
            let mut pos = TfPos {
                rank: rank_base,
                nib: gs.nib_base as usize,
                esc: gs.esc_base as usize,
            };
            let mut out = Vec::with_capacity(count);
            tf_decode(&self.l1, &self.nib, &self.esc, &mut pos, count, &mut out)?;
            return Ok(out);
        }
        self.decode_tfs(rank_base, count)
    }

    fn locate_position(&self, rank: u32, what: &str) -> Result<PosLoc<'_>, SiftError> {
        if !self.has_positions() || rank >= self.info.df {
            return Err(SiftError::CorruptIndex {
                msg: format!("{what} unavailable for rank {rank}"),
                detail: String::new(),
            });
        }
        let skip_from = |mut p: usize, count: usize| -> Result<&[u8], SiftError> {
            for _ in 0..count {
                let (used, _, _) = pos_skip(&self.pos_recs[p..])?;
                p += used;
            }
            Ok(&self.pos_recs[p..])
        };
        if (self.info.flags & SIFT_TERM_INLINE) != 0 {
            return Ok(PosLoc::Leb(skip_from(0, rank as usize)?));
        }
        let blk = (rank >> SIFT_POS_SHIFT) as usize;
        let idx = (rank as usize) & (SIFT_POS_EVERY - 1);
        if (self.info.flags & SIFT_TERM_POS2) != 0 {
            let off = self.pos_ckpts[blk] as usize;
            let end = self
                .pos_ckpts
                .get(blk + 1)
                .map_or(self.pos_recs.len(), |&e| e as usize);
            let k = SIFT_POS_EVERY.min((self.info.df as usize) - blk * SIFT_POS_EVERY);
            return Ok(PosLoc::Pos2 {
                pb: Box::new(PosBlk::open(&self.pos_recs[off..end], k)?),
                idx,
            });
        }
        Ok(PosLoc::Leb(skip_from(self.pos_ckpts[blk] as usize, idx)?))
    }

    /// Decodes the ascending occurrence positions of posting `rank` (`sift_post_positions`).
    pub fn positions(&self, rank: u32) -> Result<Vec<u32>, SiftError> {
        match self.locate_position(rank, "positions")? {
            PosLoc::Pos2 { pb, idx } => pb.get(idx),
            PosLoc::Leb(tail) => Ok(pos_decode_record(tail)?.0),
        }
    }

    /// Decodes the raw LEB128 position record for posting `rank` (for merging segments).
    pub fn position_record(&self, rank: u32) -> Result<Vec<u8>, SiftError> {
        match self.locate_position(rank, "position record")? {
            PosLoc::Pos2 { pb, idx } => pb.to_leb_record(idx),
            PosLoc::Leb(tail) => {
                let (used, _, _) = pos_skip(tail)?;
                Ok(tail[..used].to_vec())
            }
        }
    }
}

enum PosLoc<'a> {
    Pos2 { pb: Box<PosBlk>, idx: usize },
    Leb(&'a [u8]),
}

fn decode_fixed_entries<const N: usize, T>(
    blob: &[u8],
    p: &mut usize,
    count: usize,
    decode: fn([u8; N]) -> T,
    err_msg: &str,
) -> Result<Vec<T>, SiftError> {
    if blob.len().saturating_sub(*p) < count * N {
        return Err(SiftError::CorruptIndex {
            msg: err_msg.to_owned(),
            detail: String::new(),
        });
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let mut buf = [0u8; N];
        buf.copy_from_slice(&blob[*p..*p + N]);
        out.push(decode(buf));
        *p += N;
    }
    Ok(out)
}
