//! Spooled posting emission (`spool_begin`, `spool_tf`, `spool_stage`, `spool_index`,
//! `spool_grouped`, `spool_end`) split from `postw_driver.rs`.

use crate::varint::align4;
use sift_host::SiftError;

use crate::SIFT_BLKS_PER_SB;
use crate::bitmap::{BlobKind, EncodeOpts, encode_blob, tid_gid};
use crate::posting::posblk::SIFT_POS_EVERY;
use crate::posting::postw_driver::{
    EmittedTermMeta, PostwDriver, PostwHost, SpoolSlot, TermSpoolState,
};
use crate::posting::postw_logic::{
    CGroupScore, CTfCkpt, CWinDirEnt, group_score, plan_spool_end, stage_list_tf_restarts,
    tf_above_one,
};
use crate::posting::{
    SIFT_BMW128_SIZE, SIFT_GROUPED_MIN_DF, SIFT_LIST_RESTART_STEP, SIFT_POST_WINDOW,
};
use crate::rank::tf_encode_slice;
use crate::varint::put_u24;

const TF_PIECE: usize = 4096;
const SIFT_F_POFF64: u8 = 0x02;
const SIFT_GROUPED: u8 = 2;

impl PostwDriver {
    pub(crate) fn spool_begin<H: PostwHost>(&mut self, host: &mut H) -> Result<(), SiftError> {
        let pool_budget = if self.haspos {
            self.pos_share / 2
        } else {
            self.pos_share * 3 / 2
        };
        host.spool_init(
            pool_budget,
            self.pos_share / 2,
            self.fmt11,
            self.fmt64,
            self.haspos,
            self.pos_share,
        )?;
        let mut sp = TermSpoolState {
            has_bmw: self.fmt64,
            has_windir: self.fmt11,
            has_tf_ckpts: self.fmt11,
            has_list_tf: self.fmt11,
            ..TermSpoolState::default()
        };
        let n = self.keys.len();
        let mut os = n - 1;
        let last_gid = tid_gid(self.keys[n - 1]);
        while os > 0 && tid_gid(self.keys[os - 1]) == last_gid {
            os -= 1;
        }
        self.open_start = os as u32;
        if self.fmt64 && !self.bmw.is_empty() {
            let mut raw = Vec::with_capacity(self.bmw.len() * 4);
            for b in &self.bmw {
                raw.push(b.max_tf);
                raw.push(b.flags);
                raw.extend_from_slice(&b.min_dl.to_le_bytes());
            }
            host.spool_write(SpoolSlot::Bmw, &raw)?;
            sp.nbmw = self.bmw.len() as u32;
            self.bmw.clear();
        }
        if self.haspos {
            for &ck in &self.ckpt {
                Self::ckpt_write_one(host, SpoolSlot::Ckpt, ck, self.fmt64)?;
            }
            self.ckpt.clear();
            if !self.pos.is_empty() {
                host.spool_write(SpoolSlot::Pos, &self.pos)?;
                self.pos.clear();
                self.pos.shrink_to_fit();
            }
        }
        self.sp = Some(sp);
        Ok(())
    }

    fn spool_tf<H: PostwHost>(
        sp: &mut TermSpoolState,
        host: &mut H,
        tf: &[u8],
    ) -> Result<(), SiftError> {
        let mut l1 = [0u8; TF_PIECE / 8 + 1];
        let mut nib = [0u8; TF_PIECE / 2 + 1];
        let mut esc = [0u8; TF_PIECE];
        let mut i = 0usize;
        while i < tf.len() {
            let k = (tf.len() - i).min(TF_PIECE);
            let chunk = &tf[i..i + k];
            if !sp.has_l1 {
                if !tf_above_one(chunk) {
                    i += k;
                    continue;
                }
                host.spool_open_slot(SpoolSlot::L1)?;
                host.spool_open_slot(SpoolSlot::Nib)?;
                host.spool_open_slot(SpoolSlot::Esc)?;
                sp.has_l1 = true;
                let zero = [0u8; TF_PIECE / 8];
                let mut bytes = (sp.nstaged + i as u64) / 8;
                while bytes > 0 {
                    let take = (bytes as usize).min(zero.len());
                    host.spool_write(SpoolSlot::L1, &zero[..take])?;
                    bytes -= take as u64;
                }
            }
            l1.fill(0);
            nib.fill(0);
            l1[0] = sp.pend_l1;
            nib[0] = sp.pend_nib;
            let mut rank_pos = (sp.nstaged % 8) as u32;
            let mut nib_pos = sp.tfnib % 2;
            let mut esc_pos = 0u32;
            tf_encode_slice(
                &mut l1,
                &mut nib,
                &mut esc,
                &mut rank_pos,
                &mut nib_pos,
                &mut esc_pos,
                chunk,
            );
            let l1_n = (rank_pos / 8) as usize;
            let nib_n = (nib_pos / 2) as usize;
            host.spool_write(SpoolSlot::L1, &l1[..l1_n])?;
            host.spool_write(SpoolSlot::Nib, &nib[..nib_n])?;
            host.spool_write(SpoolSlot::Esc, &esc[..esc_pos as usize])?;
            sp.pend_l1 = l1[l1_n];
            sp.pend_nib = nib[nib_n];
            sp.tfnib += nib_pos - (sp.tfnib % 2);
            i += k;
        }
        Ok(())
    }

    pub(crate) fn spool_stage<H: PostwHost>(
        &mut self,
        host: &mut H,
        upto: usize,
    ) -> Result<(), SiftError> {
        let mut sp = self.sp.take().ok_or_else(|| SiftError::Invariant {
            msg: "spool_stage without spool".to_owned(),
        })?;
        let spilled = host.ks_spilled();
        let mut i = 0usize;
        while i < upto {
            if self.fmt11 && sp.win_in == 0 {
                sp.win_row_prefix = sp.nrows;
                sp.win_max_bound = 0;
            }
            let mut gs = CGroupScore::default();
            let mut ckpt = CTfCkpt::default();
            let mut has_ckpt = false;
            let mut row = [0u8; SIFT_BLKS_PER_SB];
            let (j, has_row) = group_score(
                &self.keys[..upto],
                &self.tf[..upto],
                &self.bound[..upto],
                i,
                self.fmt11,
                sp.ng,
                &mut sp.nnib,
                &mut sp.nesc,
                &mut gs,
                &mut row,
                &mut ckpt,
                &mut has_ckpt,
            );
            if has_row {
                host.spool_write(SpoolSlot::Rows, &row)?;
                sp.nrows += 1;
            }
            let mut gs_raw = [0u8; 12];
            gs_raw[0..4].copy_from_slice(&gs.nib_base.to_le_bytes());
            gs_raw[4..8].copy_from_slice(&gs.esc_base.to_le_bytes());
            gs_raw[8] = gs.bound;
            gs_raw[9] = gs.flags;
            gs_raw[10..12].copy_from_slice(&gs.blk_mask.to_le_bytes());
            host.spool_write(SpoolSlot::Gs, &gs_raw)?;
            if has_ckpt {
                let mut ck_raw = [0u8; 24];
                ck_raw[0..4].copy_from_slice(&ckpt.group_idx.to_le_bytes());
                for c in 0..3 {
                    ck_raw[4 + c * 3..7 + c * 3].copy_from_slice(&ckpt.nib_rel[c]);
                    ck_raw[13 + c * 3..16 + c * 3].copy_from_slice(&ckpt.esc_rel[c]);
                }
                ck_raw[22..24].copy_from_slice(&ckpt.reserved.to_le_bytes());
                host.spool_write(SpoolSlot::TfCkpts, &ck_raw)?;
                sp.ntf_ckpts += 1;
            }
            if self.fmt11 {
                sp.win_last_gid = tid_gid(self.keys[i]);
                sp.win_max_bound = sp.win_max_bound.max(gs.bound);
                sp.win_in += 1;
                if sp.win_in == SIFT_POST_WINDOW as u32 {
                    let wd = CWinDirEnt {
                        last_gid: put_u24(sp.win_last_gid),
                        max_bound: sp.win_max_bound,
                        row_prefix: sp.win_row_prefix,
                    };
                    let mut wd_raw = [0u8; 8];
                    wd_raw[0..3].copy_from_slice(&wd.last_gid);
                    wd_raw[3] = wd.max_bound;
                    wd_raw[4..8].copy_from_slice(&wd.row_prefix.to_le_bytes());
                    host.spool_write(SpoolSlot::Windir, &wd_raw)?;
                    sp.win_in = 0;
                }
            }
            sp.max_group_keys = sp.max_group_keys.max((j - i) as u32);
            i = j;
            sp.ng += 1;
        }
        if self.fmt11 {
            let cap = upto / SIFT_LIST_RESTART_STEP + 2;
            let mut pairs = Vec::with_capacity(cap);
            stage_list_tf_restarts(
                sp.nstaged,
                &self.tf[..upto],
                &mut sp.list_tf_nib,
                &mut sp.list_tf_esc,
                &mut pairs,
            );
            if !pairs.is_empty() {
                let mut raw = Vec::with_capacity(pairs.len() * 8);
                for p in &pairs {
                    raw.extend_from_slice(&p[0].to_le_bytes());
                    raw.extend_from_slice(&p[1].to_le_bytes());
                }
                host.spool_write(SpoolSlot::ListTfRestarts, &raw)?;
            }
        }
        host.ks_add(&self.keys[..upto])?;
        if !spilled && host.ks_spilled() {
            host.ks_spool_gate()?;
        }
        Self::spool_tf(&mut sp, host, &self.tf[..upto])?;
        for &b in &self.bound[..upto] {
            if b > sp.max_bound {
                sp.max_bound = b;
            }
        }
        sp.nstaged += upto as u64;
        self.keys.drain(..upto);
        self.tf.drain(..upto);
        self.bound.drain(..upto);
        self.open_start = 0;
        self.sp = Some(sp);
        Ok(())
    }

    fn encode_group_blob(&mut self, k: usize) {
        let opts = EncodeOpts {
            kind: Some(BlobKind::Grouped),
            ctype: self.ctype,
            bias: 0.0,
            store_tf: false,
            poff64: false,
        };
        self.out = encode_blob(&self.keys[..k], None, None, &opts);
    }

    fn for_each_ks_group<H: PostwHost, F>(
        &mut self,
        host: &mut H,
        max_group_keys: usize,
        mut f: F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(&mut H, &[u8], usize, u32) -> Result<(), SiftError>,
    {
        host.ks_read_begin()?;
        let need = max_group_keys.clamp(1, 256 * 512);
        if self.keys.len() < need {
            self.keys.resize(need, 0);
        }
        loop {
            let k = host.ks_read_group(&mut self.keys)?;
            if k == 0 {
                break;
            }
            self.encode_group_blob(k);
            let pay = u32::from_le_bytes([self.out[20], self.out[21], self.out[22], self.out[23]]);
            f(host, &self.out, k, pay)?;
        }
        self.keys.clear();
        Ok(())
    }

    fn spool_index<H: PostwHost>(
        &mut self,
        host: &mut H,
        max_group_keys: usize,
    ) -> Result<u64, SiftError> {
        host.spool_open_slot(SpoolSlot::Tbl0)?;
        host.spool_open_slot(SpoolSlot::Tbl1)?;
        host.spool_open_slot(SpoolSlot::Tbl2)?;
        let mut npayload = 0u64;
        let mut first = 0u32;
        self.for_each_ks_group(host, max_group_keys, |h, blob, k, pay| {
            h.spool_write(SpoolSlot::Tbl0, &blob[12..16])?;
            h.spool_write(SpoolSlot::Tbl1, &npayload.to_le_bytes())?;
            h.spool_write(SpoolSlot::Tbl2, &first.to_le_bytes())?;
            npayload += u64::from(pay);
            first += k as u32;
            Ok(())
        })?;
        host.spool_write(SpoolSlot::Tbl1, &npayload.to_le_bytes())?;
        host.spool_write(SpoolSlot::Tbl2, &first.to_le_bytes())?;
        Ok(npayload)
    }

    fn spool_grouped<H: PostwHost>(
        &mut self,
        host: &mut H,
        nstaged: u64,
        ng: u32,
        poff64: bool,
        max_group_keys: usize,
    ) -> Result<(), SiftError> {
        let mut hdr = [0u8; 12];
        hdr[0] = SIFT_GROUPED | if poff64 { SIFT_F_POFF64 << 4 } else { 0 };
        hdr[4..8].copy_from_slice(&(nstaged as u32).to_le_bytes());
        hdr[8..12].copy_from_slice(&ng.to_le_bytes());
        host.sw_write(&hdr)?;
        host.sw_write_spool(SpoolSlot::Tbl0)?;
        if poff64 {
            host.sw_write_spool(SpoolSlot::Tbl2)?;
            host.sw_write_spool(SpoolSlot::Tbl1)?;
        } else {
            host.sw_write_spool32(SpoolSlot::Tbl1)?;
            host.sw_write_spool(SpoolSlot::Tbl2)?;
        }
        self.for_each_ks_group(host, max_group_keys, |h, blob, _k, pay| {
            h.sw_write(&blob[32..32 + (pay as usize)])
        })
    }

    pub(crate) fn spool_end<H: PostwHost>(
        &mut self,
        host: &mut H,
    ) -> Result<EmittedTermMeta, SiftError> {
        let n_rem = self.keys.len();
        self.spool_stage(host, n_rem)?;
        let n = self.sp.as_ref().map_or(0, |s| s.nstaged);
        if !self.raw.is_empty() || self.rawstream {
            let rem = (n % (SIFT_POS_EVERY as u64)) as u32;
            self.pos_block_end(host, n - u64::from(rem), rem)?;
        }
        let mut sp = self.sp.take().ok_or_else(|| SiftError::Invariant {
            msg: "spool_end without spool".to_owned(),
        })?;
        let mut info = EmittedTermMeta {
            df: n as u32,
            max_bound: sp.max_bound,
            nnib: sp.nnib,
            ..EmittedTermMeta::default()
        };
        if self.fmt64 && n >= SIFT_BMW128_SIZE as u64 && self.bmw_in > 0 {
            let mut raw = [0u8; 4];
            raw[0] = self.bmw_cur.max_tf;
            raw[1] = self.bmw_cur.flags;
            raw[2..4].copy_from_slice(&self.bmw_cur.min_dl.to_le_bytes());
            host.spool_write(SpoolSlot::Bmw, &raw)?;
            sp.nbmw += 1;
            self.bmw_in = 0;
        }
        if self.fmt11 && sp.win_in > 0 {
            let mut wd = [0u8; 8];
            wd[0..3].copy_from_slice(&put_u24(sp.win_last_gid));
            wd[3] = sp.win_max_bound;
            wd[4..8].copy_from_slice(&sp.win_row_prefix.to_le_bytes());
            host.spool_write(SpoolSlot::Windir, &wd)?;
            sp.win_in = 0;
        }
        let max_gk = sp.max_group_keys as usize;
        let npayload = if n >= u64::from(self.grouped_min) {
            self.spool_index(host, max_gk)?
        } else {
            0
        };
        let lbytes = if n < u64::from(self.grouped_min) || n >= SIFT_GROUPED_MIN_DF as u64 {
            host.ks_encode_list(false, false, false)?
        } else {
            0
        };
        let plan = plan_spool_end(
            n,
            sp.ng,
            sp.nrows,
            sp.ntf_ckpts,
            sp.nnib,
            sp.nesc,
            self.grouped_min,
            self.fmt64,
            self.fmt11,
            self.haspos,
            self.posblk,
            self.poslen as u64,
            npayload,
            lbytes,
        );
        if plan.nbmw > 0 && u64::from(sp.nbmw) != plan.nbmw {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift: spooled BMW128 count mismatch {} != {}",
                    sp.nbmw, plan.nbmw
                ),
            });
        }
        self.check_blob_size(host, plan.clen)?;
        self.check_blob_size(host, plan.total)?;
        info.flags = plan.flags;
        info.pos_len = plan.total - plan.posoff;
        info.post_len = plan.total;
        info.codec_len = plan.clen;
        Self::emit_blob_begin(host, &mut info)?;
        let mut has_out_restarts = false;
        if plan.is_list {
            let clen = if plan.nlr > 0 {
                host.spool_open_slot(SpoolSlot::OutRestarts)?;
                has_out_restarts = true;
                host.ks_encode_list(true, sp.has_list_tf, true)?
            } else {
                host.ks_encode_list(true, false, false)?
            };
            if clen != plan.clen {
                return Err(SiftError::Invariant {
                    msg: "sift: codec size mismatch".to_owned(),
                });
            }
            for sl in [
                SpoolSlot::Gs,
                SpoolSlot::Rows,
                SpoolSlot::Tbl0,
                SpoolSlot::Tbl1,
                SpoolSlot::Tbl2,
            ] {
                host.spool_close(sl);
            }
            if sp.has_windir {
                host.spool_close(SpoolSlot::Windir);
            }
            if sp.has_tf_ckpts {
                host.spool_close(SpoolSlot::TfCkpts);
            }
            if sp.has_list_tf {
                host.spool_close(SpoolSlot::ListTfRestarts);
            }
        } else {
            self.spool_grouped(host, sp.nstaged, sp.ng, plan.poff64, max_gk)?;
            if sp.has_list_tf {
                host.spool_close(SpoolSlot::ListTfRestarts);
            }
        }
        host.ks_close();
        let pad = if plan.side != 0 || !plan.is_list {
            (align4(plan.clen) - plan.clen) as usize
        } else {
            0
        };
        if pad > 0 {
            host.sw_write(&[0u8; 3][..pad])?;
        }
        if !plan.is_list {
            if self.fmt11 {
                let mut sh = [0u8; 8];
                sh[0..4].copy_from_slice(&sp.nrows.to_le_bytes());
                sh[4..8].copy_from_slice(&sp.ntf_ckpts.to_le_bytes());
                host.sw_write(&sh)?;
                host.sw_write_spool(SpoolSlot::Windir)?;
            }
            host.sw_write_spool(SpoolSlot::Gs)?;
            host.sw_write_spool(SpoolSlot::Rows)?;
            if self.fmt11 {
                host.sw_write_spool(SpoolSlot::TfCkpts)?;
            }
        } else if has_out_restarts {
            host.sw_write_spool(SpoolSlot::OutRestarts)?;
        }
        if plan.nbmw > 0 {
            host.sw_write_spool(SpoolSlot::Bmw)?;
        } else if sp.has_bmw {
            host.spool_close(SpoolSlot::Bmw);
        }
        if sp.nnib > 0 {
            if !n.is_multiple_of(8) {
                host.spool_write(SpoolSlot::L1, &[sp.pend_l1])?;
            }
            if !sp.nnib.is_multiple_of(2) {
                host.spool_write(SpoolSlot::Nib, &[sp.pend_nib])?;
            }
            host.sw_write_spool(SpoolSlot::L1)?;
            host.sw_write_spool(SpoolSlot::Nib)?;
            host.sw_write_spool(SpoolSlot::Esc)?;
        }
        if self.haspos {
            host.sw_write_spool(SpoolSlot::Ckpt)?;
            host.sw_write_spool(SpoolSlot::Pos)?;
        }
        host.spool_finish_cleanup();
        Ok(info)
    }
}
