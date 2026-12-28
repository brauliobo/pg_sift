//! Safe streamed Format 11 LIST span loading, streamed TF range decoding,
//! and streamed BMW128 upper-bound scanning (`PostStreamState` methods).

use sift_host::SiftError;

use crate::bitmap::SIFT_GROUP_SHIFT;
use crate::posting::postw_logic::{CListRestart, CTfCkpt};
use crate::posting::stream_driver::{
    ListSpanSlice, PostStreamHost, PostStreamState, SIFT_KERN_PAD, corrupt_blob, read_meta,
};
use crate::posting::tf::CTfPos;
use crate::posting::tf::post_fmt11_bytes;
use crate::posting::tf::stream_tf_after_nib;
use crate::posting::tf::{StreamTfAfterL1Args, stream_tf_after_l1};
use crate::posting::{
    SIFT_BMW128_SHIFT, SIFT_GS_ALL_TF1, SIFT_GS_TF_CKPT, SIFT_LIST_RESTART_STEP, SiftBmw128,
};
use crate::varint::{get_u24, get_varint_n};

fn decode_list_restart(raw: &[u8]) -> CListRestart {
    CListRestart {
        codec_off: u64::from_le_bytes(raw[0..8].try_into().unwrap_or([0; 8])),
        prev_key: u64::from_le_bytes(raw[8..16].try_into().unwrap_or([0; 8])),
        nib_base: u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]),
        esc_base: u32::from_le_bytes([raw[20], raw[21], raw[22], raw[23]]),
    }
}

fn decode_tf_ckpt(raw: &[u8]) -> CTfCkpt {
    CTfCkpt {
        group_idx: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        nib_rel: [
            [raw[4], raw[5], raw[6]],
            [raw[7], raw[8], raw[9]],
            [raw[10], raw[11], raw[12]],
        ],
        esc_rel: [
            [raw[13], raw[14], raw[15]],
            [raw[16], raw[17], raw[18]],
            [raw[19], raw[20], raw[21]],
        ],
        reserved: u16::from_le_bytes([raw[22], raw[23]]),
    }
}

impl PostStreamState {
    pub(crate) fn read_list_restart<H: PostStreamHost>(
        &self,
        host: &mut H,
        idx: u32,
    ) -> Result<CListRestart, SiftError> {
        let mut raw = [0u8; 24];
        read_meta(host, self.list_restarts + u64::from(idx) * 24, &mut raw)?;
        Ok(decode_list_restart(&raw))
    }

    pub fn load_list_spans<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        sp_lo: u32,
        sp_hi: u32,
    ) -> Result<ListSpanSlice, SiftError> {
        let mut off_lo = self.list_head_len;
        let mut off_hi = self.codec_len;
        let mut prev = 0u64;
        let step = SIFT_LIST_RESTART_STEP as u32;
        let rank_lo = sp_lo * step;
        let rank_hi = (u64::from(sp_hi + 1) * u64::from(step)).min(u64::from(self.df)) as u32;
        if sp_lo > 0 {
            let rec = self.read_list_restart(host, sp_lo - 1)?;
            off_lo = rec.codec_off;
            prev = rec.prev_key;
        }
        if sp_hi < self.nlist_restart {
            let rec = self.read_list_restart(host, sp_hi)?;
            off_hi = rec.codec_off;
        }
        if off_lo > off_hi || off_hi > self.codec_len {
            return Err(corrupt_blob(self.post_off));
        }
        let len = (off_hi - off_lo) as usize;
        let need = len + SIFT_KERN_PAD;
        if self.payload.len() < need {
            self.payload.resize(need, 0);
        }
        host.on_stream_bytes(self.approx_mem_bytes());
        host.read_bytes(self.post_off + off_lo, &mut self.payload[..len])?;
        self.payload[len..need].fill(0);
        host.on_stream_group();
        self.list_span_idx = sp_hi + 1;
        self.list_span_lo = rank_lo;
        self.list_span_hi = rank_hi;
        self.list_span_prev = prev;
        Ok(ListSpanSlice {
            len,
            prev,
            n: rank_hi - rank_lo,
            rank_lo,
            rank_hi,
        })
    }

    pub fn list_seek_target_span<H: PostStreamHost>(
        &self,
        host: &mut H,
        target: u32,
    ) -> Result<u32, SiftError> {
        let cur_sp = if self.list_span_idx > 0 {
            self.list_span_idx - 1
        } else {
            0
        };
        let mut sp = cur_sp;
        if self.nlist_restart > 0 {
            let tkey = (u64::from(target) << SIFT_GROUP_SHIFT) << self.list_ob;
            let mut lo = if self.list_span_idx > 0 { cur_sp } else { 0 };
            let mut hi = self.nlist_restart;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let rec = self.read_list_restart(host, mid)?;
                if rec.prev_key < tkey {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo > sp {
                sp = lo;
            }
        }
        Ok(sp)
    }

    pub fn list_extend_spans_for_gid<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        gid: u32,
    ) -> Result<Option<ListSpanSlice>, SiftError> {
        let step = SIFT_LIST_RESTART_STEP as u32;
        let sp_lo = self.list_span_lo / step;
        let mut sp_hi = self.list_span_idx - 1;
        let mut extended = false;
        while sp_hi < self.nlist_restart {
            let rec = self.read_list_restart(host, sp_hi)?;
            let plen = ((self.codec_len - rec.codec_off) as usize).min(16);
            let mut probe = [0u8; 16];
            host.read_bytes(self.post_off + rec.codec_off, &mut probe[..plen])?;
            let Some((d, _)) = get_varint_n(&probe[..plen]) else {
                return Err(corrupt_blob(self.post_off));
            };
            if (((rec.prev_key + d) >> self.list_ob) >> SIFT_GROUP_SHIFT) != u64::from(gid) {
                break;
            }
            sp_hi += 1;
            extended = true;
        }
        if !extended {
            return Ok(None);
        }
        Ok(Some(self.load_list_spans(host, sp_lo, sp_hi)?))
    }

    fn tf_ckpt_find_stream<H: PostStreamHost>(
        &self,
        host: &mut H,
        gidx: u32,
    ) -> Result<Option<CTfCkpt>, SiftError> {
        let mut lo = 0u32;
        let mut hi = self.ntf_ckpts;
        if hi == 0 {
            return Ok(None);
        }
        let mut raw = [0u8; 24];
        if self.ntf_ckpts == self.ng && gidx < hi {
            host.read_bytes(self.tf_ckpts + u64::from(gidx) * 24, &mut raw)?;
            let ck = decode_tf_ckpt(&raw);
            if ck.group_idx == gidx {
                return Ok(Some(ck));
            }
        }
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            host.read_bytes(self.tf_ckpts + u64::from(mid) * 24, &mut raw)?;
            let ck = decode_tf_ckpt(&raw);
            if ck.group_idx < gidx {
                lo = mid + 1;
            } else if ck.group_idx > gidx {
                hi = mid;
            } else {
                return Ok(Some(ck));
            }
        }
        Ok(None)
    }

    pub fn group_all_tf1<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        gr_i: u32,
    ) -> Result<bool, SiftError> {
        let slot = self.ensure_window(host, gr_i)?;
        let w = &self.win[slot];
        Ok((w.score[(gr_i - w.first) as usize].flags & SIFT_GS_ALL_TF1) != 0)
    }

    pub fn decode_tf_range<H: PostStreamHost>(
        &mut self,
        host: &mut H,
        gr_i: u32,
        base: u32,
        n: u32,
        blk_rank: u32,
        blk_cnt: u32,
        is_block: bool,
    ) -> Result<(), SiftError> {
        let mut start_r = 0u32;
        let mut start_nib = 0u32;
        let mut start_esc = 0u32;
        let mut ne = self.nnib;
        let mut ee = self.end - self.esc;
        let exact_group = !is_block && !self.is_list;
        let l1_from: u32;
        let skip_r: u32;

        if !self.is_list {
            let slot = self.ensure_window(host, gr_i)?;
            let w = &self.win[slot];
            let i = (gr_i - w.first) as usize;
            let gs = w.score[i];
            start_nib = gs.nib_base;
            start_esc = gs.esc_base;
            ne = if i + 1 < w.n as usize {
                w.score[i + 1].nib_base
            } else {
                w.next_nib
            };
            ee = if i + 1 < w.n as usize {
                u64::from(w.score[i + 1].esc_base)
            } else {
                u64::from(w.next_esc)
            };
            if gr_i + 1 == self.ng {
                ne = self.nnib;
                ee = self.end - self.esc;
            }
            if start_nib > ne
                || ne > self.nnib
                || ne - start_nib > n
                || u64::from(start_esc) > ee
                || ee > self.end - self.esc
                || ee - u64::from(start_esc) > u64::from(n)
            {
                return Err(corrupt_blob(self.post_off));
            }
            if blk_rank > 0
                && (gs.flags & SIFT_GS_TF_CKPT) != 0
                && self.ntf_ckpts > 0
                && let Some(ck) = self.tf_ckpt_find_stream(host, gr_i)?
            {
                let cr = [n / 4, n / 2, (3 * n) / 4];
                for ci in (0..3).rev() {
                    if blk_rank >= cr[ci] {
                        start_r = cr[ci];
                        start_nib = gs.nib_base + get_u24(ck.nib_rel[ci]);
                        start_esc = gs.esc_base + get_u24(ck.esc_rel[ci]);
                        if start_nib > ne || u64::from(start_esc) > ee {
                            return Err(corrupt_blob(self.post_off));
                        }
                        break;
                    }
                }
            }
            l1_from = base + start_r;
            skip_r = blk_rank - start_r;
        } else {
            let abs_r = base + blk_rank;
            let step = SIFT_LIST_RESTART_STEP as u32;
            if self.nlist_restart > 0 && abs_r >= step {
                let ri = (abs_r / step - 1).min(self.nlist_restart - 1);
                let rec = self.read_list_restart(host, ri)?;
                l1_from = (ri + 1) * step;
                start_nib = rec.nib_base;
                start_esc = rec.esc_base;
                if start_nib > ne || u64::from(start_esc) > ee {
                    return Err(corrupt_blob(self.post_off));
                }
            } else {
                l1_from = 0;
            }
            skip_r = abs_r - l1_from;
        }

        let l1_bits = skip_r + blk_cnt;
        let lbytes = (u64::from(l1_from & 7) + u64::from(l1_bits)).div_ceil(8) as usize;
        let l1_need = lbytes + SIFT_KERN_PAD;
        if self.tf_buf.len() < l1_need {
            self.tf_buf.resize(l1_need, 0);
        }
        self.tf_buf[..l1_need].fill(0);
        host.read_bytes(self.l1 + u64::from(l1_from / 8), &mut self.tf_buf[..lbytes])?;
        let Some((skip_nib, blk_nn, nbytes, nib_read_off)) =
            stream_tf_after_l1(StreamTfAfterL1Args {
                l1: &self.tf_buf[..lbytes],
                l1_bit_off: l1_from & 7,
                skip_r,
                blk_cnt,
                start_nib,
                ne,
                start_esc,
                ee,
                exact_group,
            })
        else {
            return Err(corrupt_blob(self.post_off));
        };
        let ebytes = blk_nn as usize;
        let nib_start = lbytes + SIFT_KERN_PAD;
        let esc_start = nib_start + nbytes + SIFT_KERN_PAD;
        let total_need = esc_start + ebytes + SIFT_KERN_PAD;
        if self.tf_buf.len() < total_need {
            self.tf_buf.resize(total_need, 0);
        }
        host.on_stream_bytes(self.approx_mem_bytes());
        self.tf_buf[nib_start..nib_start + nbytes + SIFT_KERN_PAD].fill(0);
        if nbytes > 0 {
            host.read_bytes(
                self.nib + nib_read_off,
                &mut self.tf_buf[nib_start..nib_start + nbytes],
            )?;
        }
        let Some((skip_esc, blk_ne, nib_off)) = stream_tf_after_nib(
            &self.tf_buf[nib_start..nib_start + nbytes],
            start_nib,
            skip_nib,
            blk_nn,
            start_esc,
            ee,
            exact_group,
        ) else {
            return Err(corrupt_blob(self.post_off));
        };
        let blk_ne_u = blk_ne as usize;
        self.tf_buf[esc_start..esc_start + blk_ne_u + SIFT_KERN_PAD].fill(0);
        if blk_ne_u > 0 {
            host.read_bytes(
                self.esc + u64::from(start_esc) + u64::from(skip_esc),
                &mut self.tf_buf[esc_start..esc_start + blk_ne_u],
            )?;
        }
        let mut pos = CTfPos {
            rank: (l1_from & 7) + skip_r,
            nib: nib_off,
            esc: 0,
        };
        host.on_tf_decode(is_block, blk_cnt);
        let (l1_s, rest) = self.tf_buf.split_at(nib_start);
        let (nib_s, esc_s) = rest.split_at(nbytes + SIFT_KERN_PAD);
        host.decode_tf(l1_s, nib_s, esc_s, &mut pos, blk_cnt);
        Ok(())
    }

    pub fn bmw128_ub<H: PostStreamHost>(
        &self,
        host: &mut H,
        rank_lo: u32,
        mut rank_hi: u32,
        k1: f32,
        b: f32,
        avgdl: f32,
        w_scale: f32,
    ) -> Result<f32, SiftError> {
        if self.nbmw == 0 || rank_lo >= rank_hi || rank_lo >= self.df {
            return Ok(-1.0);
        }
        if rank_hi > self.df {
            rank_hi = self.df;
        }
        let blo = rank_lo >> SIFT_BMW128_SHIFT;
        let bhi = ((rank_hi - 1) >> SIFT_BMW128_SHIFT).min(self.nbmw - 1);
        let k1_1mb = k1 * (1.0 - b);
        let k1_b_inv = if avgdl > 0.0 { k1 * b / avgdl } else { 0.0 };
        let mut best = 0.0f32;
        let mut raw = [0u8; 64 * 4];
        let mut buf = [SiftBmw128::default(); 64];
        let mut i = blo;
        while i <= bhi {
            let n = (bhi - i + 1).min(64) as usize;
            host.read_bytes(self.bmw + u64::from(i) * 4, &mut raw[..n * 4])?;
            for j in 0..n {
                buf[j] = SiftBmw128::from_le_bytes([
                    raw[j * 4],
                    raw[j * 4 + 1],
                    raw[j * 4 + 2],
                    raw[j * 4 + 3],
                ]);
            }
            let s = host.bmw128_ub_scan(&buf[..n], k1_1mb, k1_b_inv, w_scale);
            if s > best {
                best = s;
            }
            i += n as u32;
        }
        Ok(if best > 0.0 { best * (1.0 + 1e-5) } else { 0.0 })
    }

    pub fn fmt11_bytes(&self) -> u64 {
        post_fmt11_bytes(self.flags, self.nlist_restart, self.nwin, self.ntf_ckpts)
    }
}
