//! Safe posting-writer state machine (in-memory & spooled emission, BMW128,
//! position block batching & streaming, Format 11 sidecars, and term reset)
//! drained from `src/bm25/bridge/{postw.c,postw_spool.c,postw_int.h}` into
//! `#![forbid(unsafe_code)]` Rust.

use crate::varint::align4;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;

use crate::SIFT_MAX_FIELDS;
use crate::bitmap::ContainerType;
use crate::posting::SIFT_BMW128_SIZE;
use crate::posting::posblk::{SIFT_POS_EVERY, posblk_put};
use crate::posting::postw_logic::{
    CBmw128, add_prep, bmw_add_batch, encode_blob_into, plan_encode,
};

const POSTW_KEEP: usize = 65_536;
const POSTW_POS_BYTES: u64 = 24;
const SIFT_POSTW_BYTES: u64 = 10;
const SIFT_INLINE_MAX: usize = 2;
const SIFT_INLINE_POS_MAX: usize = 256;

const SIFT_TERM_ALL_TF1: u8 = 0x04;
const SIFT_TERM_INLINE: u8 = 0x02;
const SIFT_TERM_POS: u8 = 0x08;

/// Spool slot IDs managed by the C host during spooled term emission.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SpoolSlot {
    L1 = 0,
    Nib = 1,
    Esc = 2,
    Ckpt = 3,
    Pos = 4,
    Bmw = 5,
    Gs = 6,
    Rows = 7,
    Windir = 8,
    TfCkpts = 9,
    ListTfRestarts = 10,
    Tbl0 = 11,
    Tbl1 = 12,
    Tbl2 = 13,
    OutRestarts = 14,
}

/// Output term metadata produced by `end_term` / `end_term_mem`.
#[derive(Copy, Clone, Debug, Default)]
pub struct EmittedTermMeta {
    pub df: u32,
    pub post_off: u64,
    pub post_len: u64,
    pub codec_len: u64,
    pub nnib: u32,
    pub pos_len: u64,
    pub inline_keys: [u64; 2],
    pub inline_tf: [u8; 2],
    pub flags: u8,
    pub max_bound: u8,
    pub inline_from_raw: bool,
}

/// Host I/O hooks for `PostwDriver`.
pub trait PostwHost {
    fn blob_max(&self, fmt64: bool) -> u64;
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn sw_tell(&self) -> u64;
    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn sw_write_spool(&mut self, slot: SpoolSlot) -> Result<(), SiftError>;
    fn sw_write_spool32(&mut self, slot: SpoolSlot) -> Result<(), SiftError>;

    #[allow(clippy::too_many_arguments)]
    fn spool_init(
        &mut self,
        pool_budget: usize,
        keys_budget: usize,
        fmt11: bool,
        fmt64: bool,
        haspos: bool,
        pos_share: usize,
    ) -> Result<(), SiftError>;
    fn spool_open_slot(&mut self, slot: SpoolSlot) -> Result<(), SiftError>;
    fn spool_write(&mut self, slot: SpoolSlot, data: &[u8]) -> Result<(), SiftError>;
    fn spool_close(&mut self, slot: SpoolSlot);
    fn spool_finish_cleanup(&mut self);

    fn ks_add(&mut self, keys: &[u64]) -> Result<(), SiftError>;
    fn ks_spilled(&self) -> bool;
    fn ks_spool_gate(&mut self) -> Result<(), SiftError>;
    fn ks_read_begin(&mut self) -> Result<(), SiftError>;
    fn ks_read_group(&mut self, out: &mut [u64]) -> Result<usize, SiftError>;
    fn ks_encode_list(
        &mut self,
        write_sw: bool,
        has_tf: bool,
        has_out: bool,
    ) -> Result<u64, SiftError>;
    fn ks_close(&mut self);

    fn rawfile_reset_write(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn rawfile_write(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn rawfile_stream_to_pos(&mut self, rawlen: usize, n: u32) -> Result<usize, SiftError>;
    fn rawfile_close(&mut self);

    fn on_header(
        &mut self,
        info: &mut EmittedTermMeta,
        inline_pos: Option<&[u8]>,
    ) -> Result<bool, SiftError>;
    fn read_pos_source(&mut self, dst: &mut [u8]) -> Result<usize, SiftError>;
}

#[derive(Debug, Default)]
pub(crate) struct TermSpoolState {
    pub(crate) has_l1: bool,
    pub(crate) has_bmw: bool,
    pub(crate) has_windir: bool,
    pub(crate) has_tf_ckpts: bool,
    pub(crate) has_list_tf: bool,
    pub(crate) nstaged: u64,
    pub(crate) nnib: u32,
    pub(crate) nesc: u32,
    pub(crate) tfnib: u32,
    pub(crate) pend_l1: u8,
    pub(crate) pend_nib: u8,
    pub(crate) ng: u32,
    pub(crate) nrows: u32,
    pub(crate) ntf_ckpts: u32,
    pub(crate) win_in: u32,
    pub(crate) win_row_prefix: u32,
    pub(crate) win_last_gid: u32,
    pub(crate) win_max_bound: u8,
    pub(crate) list_tf_nib: u32,
    pub(crate) list_tf_esc: u32,
    pub(crate) nbmw: u32,
    pub(crate) max_group_keys: u32,
    pub(crate) max_bound: u8,
}

/// Complete safe state for `SiftPostingWriter`.
#[derive(Debug)]
pub struct PostwDriver {
    pub has_sw: bool,
    pub k1: f32,
    pub b: f32,
    pub avgdl_cur: f32,
    pub avgdl_base: f32,
    pub avgdl_ref: [f32; SIFT_MAX_FIELDS],
    pub field_length_unknown: bool,
    pub grouped_min: u32,
    pub expected: u64,
    pub spool_min: u32,
    pub pos_share: usize,
    pub ctype: ContainerType,
    pub open_start: u32,
    pub keys: Vec<u64>,
    pub tf: Vec<u8>,
    pub bound: Vec<u8>,
    pub ckpt: Vec<u64>,
    pub pos: Vec<u8>,
    pub poslen: usize,
    pub out: Vec<u8>,
    pub bmw: Vec<CBmw128>,
    pub bmw_cur: CBmw128,
    pub bmw_in: u32,
    pub raw: Vec<u8>,
    pub blk: Vec<u8>,
    pub rawlen: usize,
    pub rawstream: bool,
    pub haspos: bool,
    pub posblk: bool,
    pub fmt64: bool,
    pub fmt11: bool,
    pub inline_pos_buf: [u8; SIFT_INLINE_POS_MAX],
    pub(crate) sp: Option<TermSpoolState>,
}

fn postw_stats(bound: &[u8], tf: &[u8]) -> (u8, u32, u32) {
    let mut max_b = 0u8;
    let mut nnib = 0u32;
    let mut nesc = 0u32;
    for &b in bound {
        if b > max_b {
            max_b = b;
        }
    }
    for &t in tf {
        if t > 1 {
            nnib += 1;
            if t >= 17 {
                nesc += 1;
            }
        }
    }
    (max_b, nnib, nesc)
}

impl PostwDriver {
    pub fn new(
        has_sw: bool,
        k1: f32,
        b: f32,
        avgdl: f32,
        avgdl_ref: [f32; SIFT_MAX_FIELDS],
        grouped_min: u32,
    ) -> Self {
        Self {
            has_sw,
            k1,
            b,
            avgdl_cur: avgdl,
            avgdl_base: avgdl,
            avgdl_ref,
            field_length_unknown: false,
            grouped_min,
            expected: 0,
            spool_min: 0,
            pos_share: 0,
            ctype: ContainerType::Auto,
            open_start: 0,
            keys: Vec::new(),
            tf: Vec::new(),
            bound: Vec::new(),
            ckpt: Vec::new(),
            pos: Vec::new(),
            poslen: 0,
            out: Vec::new(),
            bmw: Vec::new(),
            bmw_cur: CBmw128::default(),
            bmw_in: 0,
            raw: Vec::new(),
            blk: Vec::new(),
            rawlen: 0,
            rawstream: false,
            haspos: false,
            posblk: false,
            fmt64: false,
            fmt11: false,
            inline_pos_buf: [0; SIFT_INLINE_POS_MAX],
            sp: None,
        }
    }

    pub fn set_field(&mut self, field: i32) {
        let avg = if field < 0 {
            self.avgdl_base
        } else {
            self.avgdl_ref[field as usize]
        };
        self.field_length_unknown = field >= 0 && avg <= 0.0;
        if avg <= 0.0 || avg == self.avgdl_cur {
            return;
        }
        self.avgdl_cur = avg;
    }

    pub fn enable_spool(&mut self, term_bytes: usize) {
        if self.has_sw {
            let smin = ((term_bytes as u64) / SIFT_POSTW_BYTES)
                .max((SIFT_INLINE_MAX + 1) as u64)
                .min(i32::MAX as u64) as u32;
            self.spool_min = smin;
            self.pos_share = term_bytes / 2;
        }
    }

    pub(crate) fn check_blob_size<H: PostwHost>(
        &self,
        host: &H,
        bytes: u64,
    ) -> Result<(), SiftError> {
        if bytes > host.blob_max(self.fmt64) {
            return Err(SiftError::Limit {
                msg: format!(
                    "sift: postings of one term exceed {}",
                    if self.fmt64 { "256 GB" } else { "4 GB" }
                ),
                detail: String::new(),
                hint: "Partition the table so that each index holds fewer documents with the term."
                    .to_owned(),
            });
        }
        Ok(())
    }

    #[inline]
    fn spool_limit(&self, haspos: bool) -> u32 {
        if haspos {
            ((u64::from(self.spool_min) * SIFT_POSTW_BYTES) / POSTW_POS_BYTES)
                .max((SIFT_INLINE_MAX + 1) as u64) as u32
        } else {
            self.spool_min
        }
    }

    #[inline]
    fn spool_pos_limit(&self) -> u64 {
        (self.pos_share as u64).max((SIFT_INLINE_POS_MAX + 1) as u64)
    }

    pub(crate) fn ckpt_write_one<H: PostwHost>(
        host: &mut H,
        slot: SpoolSlot,
        v: u64,
        fmt64: bool,
    ) -> Result<(), SiftError> {
        if fmt64 {
            host.spool_write(slot, &v.to_le_bytes())
        } else {
            host.spool_write(slot, &(v as u32).to_le_bytes())
        }
    }

    fn ckpt_put<H: PostwHost>(
        &mut self,
        host: &mut H,
        rank: u64,
        at: u64,
    ) -> Result<(), SiftError> {
        self.check_blob_size(host, at)?;
        if self.sp.is_some() {
            Self::ckpt_write_one(host, SpoolSlot::Ckpt, at, self.fmt64)?;
        } else {
            let idx = (rank / (SIFT_POS_EVERY as u64)) as usize;
            if idx >= self.ckpt.len() {
                self.ckpt.resize(idx + 1, 0);
            }
            self.ckpt[idx] = at;
        }
        Ok(())
    }

    fn pos_append<H: PostwHost>(&mut self, host: &mut H, data: &[u8]) -> Result<(), SiftError> {
        self.check_blob_size(host, (self.poslen as u64) + (data.len() as u64))?;
        if self.sp.is_some() {
            host.spool_write(SpoolSlot::Pos, data)?;
        } else {
            self.pos.extend_from_slice(data);
        }
        self.poslen += data.len();
        Ok(())
    }

    fn pos_block_put<H: PostwHost>(
        &mut self,
        host: &mut H,
        raw: &[u8],
        rank: u64,
        n: u32,
    ) -> Result<(), SiftError> {
        self.blk.clear();
        posblk_put(raw, n as usize, &mut self.blk)?;
        let at = self.poslen as u64;
        self.ckpt_put(host, rank, at)?;
        let encoded = core::mem::take(&mut self.blk);
        let res = self.pos_append(host, &encoded);
        self.blk = encoded;
        res?;
        self.raw.clear();
        Ok(())
    }

    fn pos_raw_stream<H: PostwHost>(&mut self, host: &mut H) -> Result<(), SiftError> {
        if self.rawstream {
            return Ok(());
        }
        host.rawfile_reset_write(&self.raw)?;
        self.rawlen = self.raw.len();
        self.raw.clear();
        self.rawstream = true;
        Ok(())
    }

    fn pos_raw_add<H: PostwHost>(&mut self, host: &mut H, data: &[u8]) -> Result<(), SiftError> {
        let need = self.raw.len() + data.len();
        if self.sp.is_some() && need > BLCKSZ {
            self.pos_raw_stream(host)?;
        }
        if self.rawstream {
            self.check_blob_size(
                host,
                (self.poslen as u64) + (self.rawlen as u64) + (data.len() as u64),
            )?;
            host.rawfile_write(data)?;
            self.rawlen += data.len();
            return Ok(());
        }
        self.raw.extend_from_slice(data);
        Ok(())
    }

    pub(crate) fn pos_block_end<H: PostwHost>(
        &mut self,
        host: &mut H,
        rank: u64,
        n: u32,
    ) -> Result<(), SiftError> {
        if !self.rawstream {
            let raw = core::mem::take(&mut self.raw);
            let res = self.pos_block_put(host, &raw, rank, n);
            self.raw = raw;
            self.raw.clear();
            return res;
        }
        let at = self.poslen as u64;
        self.ckpt_put(host, rank, at)?;
        let added = host.rawfile_stream_to_pos(self.rawlen, n)?;
        self.poslen += added;
        self.check_blob_size(host, self.poslen as u64)?;
        self.rawstream = false;
        Ok(())
    }

    fn pos_put<H: PostwHost>(
        &mut self,
        host: &mut H,
        mut pos: &[u8],
        poslen: &[u32],
        mut rank: u64,
    ) -> Result<(), SiftError> {
        let n = poslen.len();
        if !self.posblk {
            let mut total = 0usize;
            for (i, &pl) in poslen.iter().enumerate() {
                if ((rank + i as u64) as usize).is_multiple_of(SIFT_POS_EVERY) {
                    let at = (self.poslen + total) as u64;
                    self.ckpt_put(host, rank + i as u64, at)?;
                }
                total += pl as usize;
            }
            return self.pos_append(host, &pos[..total]);
        }
        let mut i = 0usize;
        while i < n {
            let part = (rank as usize) % SIFT_POS_EVERY;
            let k = (n - i).min(SIFT_POS_EVERY - part);
            let len: usize = poslen[i..i + k].iter().map(|&x| x as usize).sum();
            let chunk = &pos[..len];
            if part == 0 && k == SIFT_POS_EVERY && (self.sp.is_none() || len <= BLCKSZ) {
                self.pos_block_put(host, chunk, rank, k as u32)?;
            } else {
                self.pos_raw_add(host, chunk)?;
                if part + k == SIFT_POS_EVERY {
                    self.pos_block_end(host, rank - (part as u64), SIFT_POS_EVERY as u32)?;
                }
            }
            pos = &pos[len..];
            i += k;
            rank += k as u64;
        }
        Ok(())
    }

    fn bmw_record<H: PostwHost>(
        &mut self,
        host: &mut H,
        tf: &[u8],
        dl: &[u16],
        staged: bool,
    ) -> Result<(), SiftError> {
        let mut out = Vec::with_capacity(tf.len() / SIFT_BMW128_SIZE + 1);
        bmw_add_batch(
            tf,
            dl,
            self.field_length_unknown,
            &mut self.bmw_cur,
            &mut self.bmw_in,
            &mut out,
        );
        if !out.is_empty() {
            if staged && let Some(ref mut sp) = self.sp {
                let mut raw = Vec::with_capacity(out.len() * 4);
                for b in &out {
                    raw.push(b.max_tf);
                    raw.push(b.flags);
                    raw.extend_from_slice(&b.min_dl.to_le_bytes());
                }
                host.spool_write(SpoolSlot::Bmw, &raw)?;
                sp.nbmw += out.len() as u32;
            } else {
                self.bmw.extend_from_slice(&out);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn add_inner<H: PostwHost>(
        &mut self,
        host: &mut H,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        pos: Option<&[u8]>,
        poslen: Option<&[u32]>,
        staged: bool,
    ) -> Result<(), SiftError> {
        let n_before = self.keys.len();
        if n_before == 0 {
            self.haspos = pos.is_some();
        } else if self.haspos != pos.is_some() {
            return Err(SiftError::Invariant {
                msg: "sift: postings of a term must all have positions or none".to_owned(),
            });
        }
        let mut new_bounds = vec![0u8; keys.len()];
        let prev_key = if n_before > 0 {
            self.keys[n_before - 1]
        } else {
            0
        };
        let rc = add_prep(
            prev_key,
            n_before as u32,
            keys,
            tf,
            dl,
            self.field_length_unknown,
            staged,
            self.k1,
            self.b,
            self.avgdl_cur,
            &mut new_bounds,
            &mut self.open_start,
        );
        if rc == 1 {
            return Err(SiftError::Invariant {
                msg: "sift: postings of a term must arrive in ascending key order".to_owned(),
            });
        }
        if rc == 2 {
            return Err(SiftError::Invariant {
                msg: "sift: posting with tf 0".to_owned(),
            });
        }
        if self.fmt64 {
            self.bmw_record(host, tf, dl, staged)?;
        }
        self.keys.extend_from_slice(keys);
        self.tf.extend_from_slice(tf);
        self.bound.extend_from_slice(&new_bounds);
        if let (Some(pbytes), Some(plens)) = (pos, poslen) {
            let base_rank = self.sp.as_ref().map_or(0, |s| s.nstaged) + (n_before as u64);
            self.pos_put(host, pbytes, plens, base_rank)?;
        }
        if !staged {
            return Ok(());
        }
        if self.sp.is_none() {
            self.spool_begin(host)?;
        }
        if self.open_start > 0 {
            let upto = self.open_start as usize;
            self.spool_stage(host, upto)?;
        }
        Ok(())
    }

    pub fn add<H: PostwHost>(
        &mut self,
        host: &mut H,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        pos: Option<&[u8]>,
        poslen: Option<&[u32]>,
    ) -> Result<(), SiftError> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut addpos = 0u64;
        if self.sp.is_none()
            && self.spool_min != 0
            && let Some(pl) = poslen
        {
            for &x in pl {
                addpos += u64::from(x);
            }
        }
        let need_stage = self.sp.is_some()
            || (self.spool_min != 0
                && (((self.keys.len() + keys.len()) as u64).max(self.expected)
                    >= u64::from(self.spool_limit(pos.is_some()))
                    || (pos.is_some()
                        && (self.poslen as u64) + (self.raw.len() as u64) + addpos
                            >= self.spool_pos_limit())));
        self.add_inner(host, keys, tf, dl, pos, poslen, need_stage)
    }

    pub fn add_source<H: PostwHost>(
        &mut self,
        host: &mut H,
        key: u64,
        tf: u8,
        dl: u16,
        prefix: &[u8],
    ) -> Result<(), SiftError> {
        self.add_inner(host, &[key], &[tf], &[dl], Some(prefix), None, true)?;
        let rank = self.sp.as_ref().map_or(0, |s| s.nstaged) + (self.keys.len() as u64) - 1;
        if self.posblk {
            self.pos_raw_stream(host)?;
        } else if (rank as usize).is_multiple_of(SIFT_POS_EVERY) {
            let at = self.poslen as u64;
            self.ckpt_put(host, rank, at)?;
        }
        let mut buf = [0u8; BLCKSZ];
        let mut first = true;
        let mut len = prefix.len();
        loop {
            let chunk = if first { prefix } else { &buf[..len] };
            if self.posblk {
                self.pos_raw_add(host, chunk)?;
            } else {
                self.pos_append(host, chunk)?;
            }
            first = false;
            host.check_interrupts()?;
            len = host.read_pos_source(&mut buf)?;
            if len == 0 {
                break;
            }
        }
        if self.posblk && ((rank + 1) as usize).is_multiple_of(SIFT_POS_EVERY) {
            self.pos_block_end(
                host,
                rank + 1 - (SIFT_POS_EVERY as u64),
                SIFT_POS_EVERY as u32,
            )?;
        }
        Ok(())
    }

    fn encode_mem<H: PostwHost>(
        &mut self,
        host: &mut H,
    ) -> Result<(EmittedTermMeta, bool), SiftError> {
        let n = self.keys.len();
        if n == 0 {
            return Err(SiftError::Invariant {
                msg: "sift: term without postings".to_owned(),
            });
        }
        let inline_len = if self.posblk {
            self.raw.len()
        } else {
            self.poslen
        };
        let (max_bound, nnib, nesc) = postw_stats(&self.bound, &self.tf);
        let mut info = EmittedTermMeta {
            df: n as u32,
            nnib,
            max_bound,
            flags: if nnib == 0 { SIFT_TERM_ALL_TF1 } else { 0 },
            ..EmittedTermMeta::default()
        };
        if n <= SIFT_INLINE_MAX && (!self.haspos || inline_len <= SIFT_INLINE_POS_MAX) {
            self.populate_inline_meta(&mut info, n, inline_len);
            return Ok((info, false));
        }
        if !self.raw.is_empty() {
            let rem = n % SIFT_POS_EVERY;
            let raw = core::mem::take(&mut self.raw);
            let res = self.pos_block_put(host, &raw, (n - rem) as u64, rem as u32);
            self.raw = raw;
            self.raw.clear();
            res?;
        }
        let plan = plan_encode(
            &self.keys,
            &self.tf,
            nnib,
            nesc,
            self.grouped_min,
            self.ctype,
            self.fmt64,
            self.fmt11,
            self.haspos,
            self.posblk,
            self.poslen as u64,
        );
        self.check_blob_size(host, plan.total)?;
        self.out.clear();
        self.out.resize(plan.total as usize, 0);
        let ok = encode_blob_into(
            &plan,
            &self.keys,
            &self.tf,
            &self.bound,
            nnib,
            self.ctype,
            self.fmt64,
            self.fmt11,
            &self.bmw,
            self.bmw_cur,
            self.bmw_in,
            self.haspos,
            &self.ckpt,
            &self.pos,
            &mut self.out,
        );
        if !ok {
            return Err(SiftError::Invariant {
                msg: "sift: codec size mismatch".to_owned(),
            });
        }
        info.flags = plan.flags;
        info.pos_len = if self.haspos {
            plan.total - plan.posoff
        } else {
            0
        };
        info.post_len = plan.total;
        info.codec_len = plan.clen;
        Ok((info, true))
    }

    pub(crate) fn emit_blob_begin<H: PostwHost>(
        host: &mut H,
        info: &mut EmittedTermMeta,
    ) -> Result<(), SiftError> {
        if !host.on_header(info, None)? {
            let cur = host.sw_tell();
            let pad = (align4(cur) - cur) as usize;
            if pad > 0 {
                host.sw_write(&[0u8; 3][..pad])?;
            }
            info.post_off = host.sw_tell();
        }
        Ok(())
    }

    fn reset_vec_cap<T>(v: &mut Vec<T>, max_keep: usize) {
        if v.capacity() > max_keep {
            *v = Vec::new();
        } else {
            v.clear();
        }
    }

    pub fn term_done<H: PostwHost>(&mut self, host: &mut H) {
        Self::reset_vec_cap(&mut self.keys, POSTW_KEEP);
        Self::reset_vec_cap(&mut self.tf, POSTW_KEEP);
        Self::reset_vec_cap(&mut self.bound, POSTW_KEEP);
        Self::reset_vec_cap(&mut self.ckpt, POSTW_KEEP);
        Self::reset_vec_cap(&mut self.pos, POSTW_KEEP * 4);
        Self::reset_vec_cap(&mut self.out, POSTW_KEEP * 4);
        Self::reset_vec_cap(&mut self.raw, POSTW_KEEP * 4);
        Self::reset_vec_cap(&mut self.blk, POSTW_KEEP * 4);
        Self::reset_vec_cap(&mut self.bmw, POSTW_KEEP / SIFT_BMW128_SIZE);
        host.rawfile_close();
        self.bmw_in = 0;
        self.poslen = 0;
        self.expected = 0;
        self.rawstream = false;
        self.rawlen = 0;
    }

    pub fn end_term<H: PostwHost>(&mut self, host: &mut H) -> Result<EmittedTermMeta, SiftError> {
        let info = if self.sp.is_some() {
            self.spool_end(host)?
        } else {
            let (mut meta, has_blob) = self.encode_mem(host)?;
            if has_blob {
                Self::emit_blob_begin(host, &mut meta)?;
                host.sw_write(&self.out[..meta.post_len as usize])?;
            } else {
                let inl_pos = if (meta.flags & SIFT_TERM_POS) != 0 {
                    Some(&self.inline_pos_buf[..meta.pos_len as usize])
                } else {
                    None
                };
                let _ = host.on_header(&mut meta, inl_pos)?;
            }
            meta
        };
        self.term_done(host);
        Ok(info)
    }

    fn populate_inline_meta(&mut self, info: &mut EmittedTermMeta, n: usize, inline_len: usize) {
        info.flags |= SIFT_TERM_INLINE;
        info.inline_keys[..n].copy_from_slice(&self.keys[..n]);
        info.inline_tf[..n].copy_from_slice(&self.tf[..n]);
        if !self.haspos {
            return;
        }
        info.flags |= SIFT_TERM_POS;
        info.pos_len = inline_len as u64;
        info.inline_from_raw = self.posblk;
        let src = if self.posblk {
            &self.raw[..inline_len]
        } else {
            &self.pos[..inline_len]
        };
        self.inline_pos_buf[..inline_len].copy_from_slice(src);
    }

    pub fn end_term_mem_prep<H: PostwHost>(
        &mut self,
        host: &mut H,
    ) -> Result<(EmittedTermMeta, bool), SiftError> {
        self.encode_mem(host)
    }
}
