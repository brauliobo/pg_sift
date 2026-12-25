//! Term posting blob writer (`SiftPostingWriter`), matching `src/bm25/postw/postw.c`.

use sift_host::SiftError;

use crate::bitmap::{
    BlobKind, ContainerType, EncodeOpts, ListEncoder, SIFT_LIST_BLOCK, SiftTid, encode_blob,
    encode_blob_size, tid_blk, tid_gid, tid_off,
};
use crate::dict::{
    SIFT_INLINE_MAX, SIFT_INLINE_POS_MAX, SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_FMT11,
    SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_POS2, SIFT_TERM_POS64, SIFT_TERM_SPARSE, TermInfo,
};
use crate::posting::posblk::{SIFT_POS_EVERY, posblk_put};
use crate::posting::{
    SIFT_BLKBOUND_MIN, SIFT_BMW128_SIZE, SIFT_GROUPED_MIN_DF, SIFT_GS_ALL_TF1, SIFT_GS_BLKBOUND,
    SIFT_GS_TF_CKPT, SIFT_LIST_RESTART_BLOCKS, SIFT_POST_WINDOW, SIFT_TF_CKPT_MIN, ScoreRef,
    SiftBmw128, SiftGroupScore, SiftGroupedSideHdr, SiftListRestart, SiftTfCkpt, SiftWinDirEnt,
    bound_u8, list_restart_count, tf_encode,
};
use crate::stream::{PageSink, StreamWriter};
use crate::varint::{align4, put_u24};
use crate::{SIFT_BLK_SHIFT, SIFT_BLKS_PER_SB, SIFT_SB_PAGES};

/// Term posting writer supporting `FMT1..FMT11` (`SiftPostingWriter`).
#[derive(Debug)]
pub struct PostingWriter {
    ref_base: ScoreRef,
    cur_avgdl: f32,
    field_length_unknown: bool,
    pub grouped_min_df: usize,
    pub ctype: ContainerType,
    pub posblk: bool,
    pub fmt64: bool,
    pub fmt11: bool,
    keys: Vec<SiftTid>,
    tf: Vec<u8>,
    bounds: Vec<u8>,
    bmw: Vec<SiftBmw128>,
    bmw_cur: SiftBmw128,
    bmw_in: usize,
    has_pos: bool,
    pos_raw: Vec<u8>,
    pos_bytes: Vec<u8>,
    pos_ckpts: Vec<u64>,
}

impl PostingWriter {
    pub fn new(score_ref: ScoreRef) -> Self {
        Self {
            ref_base: score_ref,
            cur_avgdl: score_ref.avgdl,
            field_length_unknown: false,
            grouped_min_df: SIFT_GROUPED_MIN_DF,
            ctype: ContainerType::Auto,
            posblk: false,
            fmt64: false,
            fmt11: false,
            keys: Vec::new(),
            tf: Vec::new(),
            bounds: Vec::new(),
            bmw: Vec::new(),
            bmw_cur: SiftBmw128::default(),
            bmw_in: 0,
            has_pos: false,
            pos_raw: Vec::new(),
            pos_bytes: Vec::new(),
            pos_ckpts: Vec::new(),
        }
    }

    pub fn configure_format(&mut self, fmt: u8) {
        self.ctype = if fmt >= 3 {
            ContainerType::Packed
        } else {
            ContainerType::Auto
        };
        self.posblk = fmt >= 4;
        self.fmt64 = fmt >= 10;
        self.fmt11 = fmt >= 11;
    }

    pub fn set_field(&mut self, field_0based: Option<usize>) {
        match field_0based {
            None => {
                self.cur_avgdl = self.ref_base.avgdl;
                self.field_length_unknown = false;
            }
            Some(f) => {
                let avg = self.ref_base.avgdl_ref.get(f).copied().unwrap_or(0.0);
                self.field_length_unknown = avg <= 0.0;
                if avg > 0.0 {
                    self.cur_avgdl = avg;
                }
            }
        }
    }

    fn reset(&mut self) {
        self.keys.clear();
        self.tf.clear();
        self.bounds.clear();
        self.bmw.clear();
        self.bmw_cur = SiftBmw128::default();
        self.bmw_in = 0;
        self.has_pos = false;
        self.pos_raw.clear();
        self.pos_bytes.clear();
        self.pos_ckpts.clear();
    }

    /// Appends one posting `(key, tf, dl, optional_pos_record)` in strictly ascending key order.
    pub fn add(
        &mut self,
        key: SiftTid,
        tf: u8,
        dl: u16,
        pos_record: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        if tf == 0 {
            return Err(SiftError::Invariant {
                msg: "posting with tf 0".to_owned(),
            });
        }
        if let Some(&prev) = self.keys.last()
            && key <= prev
        {
            return Err(SiftError::Invariant {
                msg: "postings of a term must arrive in strictly ascending key order".to_owned(),
            });
        }
        if self.keys.is_empty() {
            self.has_pos = pos_record.is_some();
        } else if self.has_pos != pos_record.is_some() {
            return Err(SiftError::Invariant {
                msg: "postings of a term must all have positions or none".to_owned(),
            });
        }

        let edl = if self.field_length_unknown { 0 } else { dl };
        let b = bound_u8(
            self.ref_base.k1,
            self.ref_base.b,
            self.cur_avgdl,
            u32::from(tf),
            u32::from(edl),
        );
        let rank = self.keys.len();
        self.keys.push(key);
        self.tf.push(tf);
        self.bounds.push(b);

        if self.fmt64 {
            if self.bmw_in == 0 {
                self.bmw_cur = SiftBmw128 {
                    max_tf: tf,
                    flags: 0,
                    min_dl: edl,
                };
            } else {
                if tf > self.bmw_cur.max_tf {
                    self.bmw_cur.max_tf = tf;
                }
                if edl < self.bmw_cur.min_dl {
                    self.bmw_cur.min_dl = edl;
                }
            }
            self.bmw_in += 1;
            if self.bmw_in == SIFT_BMW128_SIZE {
                self.bmw.push(self.bmw_cur);
                self.bmw_in = 0;
            }
        }

        if let Some(rec) = pos_record {
            if self.posblk {
                self.pos_raw.extend_from_slice(rec);
                if (rank + 1).is_multiple_of(SIFT_POS_EVERY) {
                    self.pos_ckpts.push(self.pos_bytes.len() as u64);
                    posblk_put(&self.pos_raw, SIFT_POS_EVERY, &mut self.pos_bytes)?;
                    self.pos_raw.clear();
                }
            } else {
                if rank.is_multiple_of(SIFT_POS_EVERY) {
                    self.pos_ckpts.push(self.pos_bytes.len() as u64);
                }
                self.pos_bytes.extend_from_slice(rec);
            }
        }
        Ok(())
    }

    fn count_groups(&self) -> (usize, usize, usize) {
        let mut ng = 0usize;
        let mut nrows = 0usize;
        let mut ntf_ckpts = 0usize;
        let mut i = 0usize;
        while i < self.keys.len() {
            let g0 = tid_gid(self.keys[i]);
            let mut tf1 = true;
            let mut j = i;
            while j < self.keys.len() && tid_gid(self.keys[j]) == g0 {
                if self.tf[j] > 1 {
                    tf1 = false;
                }
                j += 1;
            }
            let cnt = j - i;
            if cnt >= SIFT_BLKBOUND_MIN {
                nrows += 1;
            }
            if self.fmt11 && !tf1 && cnt >= SIFT_TF_CKPT_MIN {
                ntf_ckpts += 1;
            }
            ng += 1;
            i = j;
        }
        (ng, nrows, ntf_ckpts)
    }

    fn grouped_pays(&self, ng: usize, nrows: usize, ntf_ckpts: usize) -> bool {
        let n = self.keys.len();
        if n < SIFT_GROUPED_MIN_DF {
            return true;
        }
        let gopts = EncodeOpts {
            kind: Some(BlobKind::Grouped),
            ctype: self.ctype,
            ..EncodeOpts::default()
        };
        let lopts = EncodeOpts {
            kind: Some(BlobKind::List),
            ctype: self.ctype,
            ..EncodeOpts::default()
        };
        let mut gbytes = encode_blob_size(&self.keys, None, &gopts)
            + ng * SiftGroupScore::WIRE_SIZE
            + nrows * SIFT_BLKS_PER_SB;
        let mut lbytes = encode_blob_size(&self.keys, None, &lopts);
        if self.fmt11 {
            let nwin = ng.div_ceil(SIFT_POST_WINDOW);
            gbytes += SiftGroupedSideHdr::WIRE_SIZE
                + nwin * SiftWinDirEnt::WIRE_SIZE
                + ntf_ckpts * SiftTfCkpt::WIRE_SIZE;
            lbytes += list_restart_count(n as u32) * SiftListRestart::WIRE_SIZE;
        }
        gbytes * 10 <= lbytes * 11
    }

    /// Finishes the current term in memory, returning `(TermInfo, Option<blob_bytes>)`.
    /// `None` blob means the term is stored inline in the dictionary entry.
    pub fn finish_mem(&mut self) -> Result<(TermInfo, Option<Vec<u8>>), SiftError> {
        let n = self.keys.len();
        if n == 0 {
            return Err(SiftError::Invariant {
                msg: "term without postings".to_owned(),
            });
        }
        let max_bound = self.bounds.iter().copied().max().unwrap_or(1);
        let nnib = self.tf.iter().filter(|&&t| t > 1).count() as u32;
        let mut info = TermInfo {
            df: n as u32,
            ldf: n as u32,
            nnib,
            max_bound,
            slot: -1,
            ..TermInfo::default()
        };
        if nnib == 0 {
            info.flags |= SIFT_TERM_ALL_TF1;
        }

        let inline_len = if self.posblk {
            self.pos_raw.len()
        } else {
            self.pos_bytes.len()
        };
        if n <= SIFT_INLINE_MAX && (!self.has_pos || inline_len <= SIFT_INLINE_POS_MAX) {
            info.flags |= SIFT_TERM_INLINE;
            for i in 0..n {
                info.inline_keys[i] = self.keys[i];
                info.inline_tf[i] = self.tf[i];
            }
            if self.has_pos {
                info.flags |= SIFT_TERM_POS;
                info.pos_len = inline_len as u64;
                info.inline_pos = if self.posblk {
                    self.pos_raw.clone()
                } else {
                    self.pos_bytes.clone()
                };
            }
            self.reset();
            return Ok((info, None));
        }

        if self.has_pos && self.posblk && !self.pos_raw.is_empty() {
            let rem = n % SIFT_POS_EVERY;
            self.pos_ckpts.push(self.pos_bytes.len() as u64);
            posblk_put(&self.pos_raw, rem, &mut self.pos_bytes)?;
            self.pos_raw.clear();
        }

        let (mut ng, mut nrows, mut ntf_ckpts) = self.count_groups();
        let use_grouped = n >= self.grouped_min_df && self.grouped_pays(ng, nrows, ntf_ckpts);
        if !use_grouped {
            info.flags |= SIFT_TERM_SPARSE;
            ng = 0;
            nrows = 0;
            ntf_ckpts = 0;
        }

        let mut opts = EncodeOpts {
            kind: Some(if use_grouped {
                BlobKind::Grouped
            } else {
                BlobKind::List
            }),
            ctype: self.ctype,
            bias: 1.0,
            store_tf: false,
            poff64: false,
        };

        let nlr = if self.fmt11 && !use_grouped {
            list_restart_count(n as u32)
        } else {
            0
        };

        let mut list_restarts = Vec::with_capacity(nlr);
        let codec_bytes = if nlr > 0 {
            let maxoff = self.keys.iter().map(|&t| tid_off(t)).max().unwrap_or(1);
            let mut enc = ListEncoder::default();
            let mut buf = Vec::new();
            enc.write_head(n as u32, maxoff, &mut buf);
            let mut nib = 0u32;
            let mut esc = 0u32;
            for (b, chunk) in self.keys.chunks(SIFT_LIST_BLOCK).enumerate() {
                if b > 0 && b % SIFT_LIST_RESTART_BLOCKS == 0 {
                    list_restarts.push(SiftListRestart {
                        codec_off: buf.len() as u64,
                        prev_key: enc.prev,
                        nib_base: nib,
                        esc_base: esc,
                    });
                }
                enc.write_block(chunk, &mut buf);
                let base = b * SIFT_LIST_BLOCK;
                for &t in &self.tf[base..base + chunk.len()] {
                    if t > 1 {
                        nib += 1;
                        if t >= 17 {
                            esc += 1;
                        }
                    }
                }
            }
            buf
        } else {
            let mut clen = encode_blob_size(&self.keys, None, &opts);
            if use_grouped && self.fmt64 && clen > u32::MAX as usize {
                opts.poff64 = true;
                clen = encode_blob_size(&self.keys, None, &opts);
            }
            let b = encode_blob(&self.keys, None, None, &opts);
            debug_assert_eq!(b.len(), clen);
            b
        };
        let clen = codec_bytes.len() as u64;

        if self.fmt64 && n >= SIFT_BMW128_SIZE {
            info.flags |= SIFT_TERM_BMW128;
        }
        if self.fmt11 {
            info.flags |= SIFT_TERM_FMT11;
        }

        // Build sidecar
        let mut sidecar = Vec::new();
        if use_grouped {
            let mut gs_vec = Vec::with_capacity(ng);
            let mut blk_rows = Vec::with_capacity(nrows * SIFT_BLKS_PER_SB);
            let mut windir = Vec::new();
            let mut tf_ckpts = Vec::with_capacity(ntf_ckpts);

            let mut nib = 0u32;
            let mut esc = 0u32;
            let mut row_cnt = 0u32;
            let mut win_in = 0usize;
            let mut win_row_prefix = 0u32;
            let mut win_last_gid = 0u32;
            let mut win_max_bound = 0u8;

            let mut i = 0usize;
            let mut gidx = 0u32;
            while i < n {
                if self.fmt11 && win_in == 0 {
                    win_row_prefix = row_cnt;
                    win_max_bound = 0;
                }
                let g0 = tid_gid(self.keys[i]);
                let mut blk = [0u8; SIFT_BLKS_PER_SB];
                let mut blk_mask = 0u16;
                let mut tf1 = true;
                let nib_base = nib;
                let esc_base = esc;
                let mut j = i;
                while j < n && tid_gid(self.keys[j]) == g0 {
                    let b = ((tid_blk(self.keys[j]) & ((SIFT_SB_PAGES as u32) - 1))
                        >> SIFT_BLK_SHIFT) as usize;
                    blk_mask |= 1u16 << b;
                    if self.bounds[j] > blk[b] {
                        blk[b] = self.bounds[j];
                    }
                    if self.tf[j] > 1 {
                        tf1 = false;
                        nib += 1;
                        if self.tf[j] >= 17 {
                            esc += 1;
                        }
                    }
                    j += 1;
                }
                let cnt = j - i;
                let gbound = blk.iter().copied().max().unwrap_or(0);
                let mut gflags = if tf1 { SIFT_GS_ALL_TF1 } else { 0 };
                if cnt >= SIFT_BLKBOUND_MIN {
                    gflags |= SIFT_GS_BLKBOUND;
                    blk_rows.extend_from_slice(&blk);
                    row_cnt += 1;
                }
                if self.fmt11 && !tf1 && cnt >= SIFT_TF_CKPT_MIN {
                    gflags |= SIFT_GS_TF_CKPT;
                    let r = [cnt / 4, cnt / 2, (3 * cnt) / 4];
                    let mut ck = SiftTfCkpt {
                        group_idx: gidx,
                        ..SiftTfCkpt::default()
                    };
                    let mut nr = 0u32;
                    let mut er = 0u32;
                    let mut ci = 0usize;
                    for m in 0..r[2] {
                        if self.tf[i + m] > 1 {
                            nr += 1;
                            if self.tf[i + m] >= 17 {
                                er += 1;
                            }
                        }
                        while ci < 3 && m + 1 == r[ci] {
                            ck.nib_rel[ci] = put_u24(nr);
                            ck.esc_rel[ci] = put_u24(er);
                            ci += 1;
                        }
                    }
                    tf_ckpts.push(ck);
                }
                gs_vec.push(SiftGroupScore {
                    nib_base,
                    esc_base,
                    bound: gbound,
                    flags: gflags,
                    blk_mask: if self.fmt11 { blk_mask } else { 0 },
                });
                if self.fmt11 {
                    win_last_gid = g0;
                    if gbound > win_max_bound {
                        win_max_bound = gbound;
                    }
                    win_in += 1;
                    if win_in == SIFT_POST_WINDOW {
                        windir.push(SiftWinDirEnt {
                            last_gid: put_u24(win_last_gid),
                            max_bound: win_max_bound,
                            row_prefix: win_row_prefix,
                        });
                        win_in = 0;
                    }
                }
                i = j;
                gidx += 1;
            }
            if self.fmt11 && win_in > 0 {
                windir.push(SiftWinDirEnt {
                    last_gid: put_u24(win_last_gid),
                    max_bound: win_max_bound,
                    row_prefix: win_row_prefix,
                });
            }

            if self.fmt11 {
                let shdr = SiftGroupedSideHdr {
                    total_rows: row_cnt,
                    total_tf_ckpts: tf_ckpts.len() as u32,
                };
                sidecar.extend_from_slice(&shdr.to_le_bytes());
                for wd in &windir {
                    sidecar.extend_from_slice(&wd.to_le_bytes());
                }
            }
            for gs in &gs_vec {
                sidecar.extend_from_slice(&gs.to_le_bytes());
            }
            sidecar.extend_from_slice(&blk_rows);
            for ck in &tf_ckpts {
                sidecar.extend_from_slice(&ck.to_le_bytes());
            }
        } else if !list_restarts.is_empty() {
            for r in &list_restarts {
                sidecar.extend_from_slice(&r.to_le_bytes());
            }
        }

        if (info.flags & SIFT_TERM_BMW128) != 0 {
            for b in &self.bmw {
                sidecar.extend_from_slice(&b.to_le_bytes());
            }
            if self.bmw_in > 0 {
                sidecar.extend_from_slice(&self.bmw_cur.to_le_bytes());
            }
        }

        if nnib > 0 {
            let (l1, nib, esc) = tf_encode(&self.tf);
            sidecar.extend_from_slice(&l1);
            sidecar.extend_from_slice(&nib);
            sidecar.extend_from_slice(&esc);
        }

        let mut out = codec_bytes;
        if !sidecar.is_empty() {
            let pad = (align4(clen) - clen) as usize;
            out.resize(out.len() + pad, 0);
            out.extend_from_slice(&sidecar);
        }

        if self.has_pos {
            let pos_start = out.len();
            info.flags |= SIFT_TERM_POS;
            if self.posblk {
                info.flags |= SIFT_TERM_POS2;
            }
            if self.fmt64 {
                info.flags |= SIFT_TERM_POS64;
                for &ck in &self.pos_ckpts {
                    out.extend_from_slice(&ck.to_le_bytes());
                }
            } else {
                for &ck in &self.pos_ckpts {
                    out.extend_from_slice(&(ck as u32).to_le_bytes());
                }
            }
            out.extend_from_slice(&self.pos_bytes);
            info.pos_len = (out.len() - pos_start) as u64;
        }

        info.codec_len = clen;
        info.post_len = out.len() as u64;
        self.reset();
        Ok((info, Some(out)))
    }

    /// Finishes the current term and writes its blob (4-byte aligned) to `sw`.
    pub fn finish_stream<S: PageSink>(
        &mut self,
        sw: &mut StreamWriter<'_, S>,
    ) -> Result<TermInfo, SiftError> {
        let (mut info, blob) = self.finish_mem()?;
        if let Some(bytes) = blob {
            sw.pad4()?;
            info.post_off = sw.tell();
            sw.write(&bytes)?;
        }
        Ok(info)
    }
}
