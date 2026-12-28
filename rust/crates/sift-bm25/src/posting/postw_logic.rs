#![forbid(unsafe_code)]

//! Safe posting-writer encoding, BMW128 aggregation, Format 11 sidecar generation,
//! LIST restart coding, and spool-end layout planning.

use crate::bitmap::{
    BlobKind, ContainerType, EncodeOpts, ListEncoder, SIFT_GROUP_PAGES, SIFT_LIST_BLOCK,
    encode_blob, encode_blob_size, tid_blk, tid_gid, tid_off,
};
use crate::dict::{
    SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_FMT11, SIFT_TERM_POS, SIFT_TERM_POS2,
    SIFT_TERM_POS64, SIFT_TERM_SPARSE,
};
use crate::posting::{
    SIFT_BLKBOUND_MIN, SIFT_BMW128_SIZE, SIFT_GROUPED_MIN_DF, SIFT_GS_ALL_TF1, SIFT_GS_BLKBOUND,
    SIFT_GS_TF_CKPT, SIFT_LIST_RESTART_BLOCKS, SIFT_LIST_RESTART_STEP, SIFT_POST_WINDOW,
    SIFT_TF_CKPT_MIN, bound_u8, list_restart_count,
};
use crate::rank::tf_encode_slice;
use crate::varint::align4;
use crate::walk_verify::SIFT_POS_EVERY;
use crate::{SIFT_BLK_SHIFT, SIFT_BLKS_PER_SB};

/// C-ABI mirror of `SiftGroupScore` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CGroupScore {
    pub nib_base: u32,
    pub esc_base: u32,
    pub bound: u8,
    pub flags: u8,
    pub blk_mask: u16,
}

/// C-ABI mirror of `SiftWinDirEnt` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CWinDirEnt {
    pub last_gid: [u8; 3],
    pub max_bound: u8,
    pub row_prefix: u32,
}

/// C-ABI mirror of `SiftTfCkpt` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CTfCkpt {
    pub group_idx: u32,
    pub nib_rel: [[u8; 3]; 3],
    pub esc_rel: [[u8; 3]; 3],
    pub reserved: u16,
}

/// C-ABI mirror of `SiftListRestart` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CListRestart {
    pub codec_off: u64,
    pub prev_key: u64,
    pub nib_base: u32,
    pub esc_base: u32,
}

/// C-ABI mirror of `SiftBmw128` (4 bytes).
pub use super::SiftBmw128 as CBmw128;

/// Layout plan returned by `plan_encode` for in-memory posting blob emission.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PostwEncodePlan {
    pub ng: u32,
    pub nrows: u32,
    pub ntf_ckpts: u32,
    pub nlr: u64,
    pub nbmw: u64,
    pub nck: u64,
    pub clen: u64,
    pub side: u64,
    pub total: u64,
    pub posoff: u64,
    pub flags: u8,
    pub is_list: bool,
    pub poff64: bool,
}

/// Layout plan returned by `plan_spool_end` for spooled posting blob emission.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PostwSpoolPlan {
    pub clen: u64,
    pub side: u64,
    pub gbytes: u64,
    pub total: u64,
    pub posoff: u64,
    pub nbmw: u64,
    pub nlr: u64,
    pub flags: u8,
    pub is_list: bool,
    pub poff64: bool,
}

#[inline]
const fn put_u24(v: u32) -> [u8; 3] {
    [
        (v & 0xff) as u8,
        ((v >> 8) & 0xff) as u8,
        ((v >> 16) & 0xff) as u8,
    ]
}

#[inline]
const fn grouped_pays_ratio(gbytes: u64, lbytes: u64) -> bool {
    gbytes.saturating_mul(10) <= lbytes.saturating_mul(11)
}

#[derive(Debug)]
pub struct AddPrepArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub prev_key: u64,
    pub n_before: u32,
    pub keys: &'a0 [u64],
    pub tf: &'a1 [u8],
    pub dl: &'a2 [u16],
    pub field_length_unknown: bool,
    pub staged: bool,
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub bound_out: &'a3 mut [u8],
    pub open_start_io: &'a4 mut u32,
}
/// Validates ascending keys and non-zero `tf`, computes 8-bit bounds, and tracks `open_start`.
/// Returns `0` on success, `1` on key-order violation, `2` on zero `tf`.
pub fn add_prep(
    AddPrepArgs {
        prev_key,
        n_before,
        keys,
        tf,
        dl,
        field_length_unknown,
        staged,
        k1,
        b,
        avgdl,
        bound_out,
        open_start_io,
    }: AddPrepArgs<'_, '_, '_, '_, '_>,
) -> i32 {
    let mut last_key = prev_key;
    for i in 0..keys.len() {
        let key = keys[i];
        let has_prev = n_before > 0 || i > 0;
        if has_prev && key <= last_key {
            return 1;
        }
        let t = tf[i];
        if t == 0 {
            return 2;
        }
        let edl = if field_length_unknown { 0 } else { dl[i] };
        bound_out[i] = bound_u8(k1, b, avgdl, u32::from(t), u32::from(edl));
        if staged && has_prev && tid_gid(key) != tid_gid(last_key) {
            *open_start_io = n_before + (i as u32);
        }
        last_key = key;
    }
    0
}

/// Folds `(tf[..n], dl[..n])` into `(cur, cur_in)` BMW128 accumulator, pushing completed
/// 128-doc BMW128 blocks into `emitted`.
pub fn bmw_add_batch(
    tf: &[u8],
    dl: &[u16],
    field_length_unknown: bool,
    cur: &mut CBmw128,
    cur_in: &mut u32,
    emitted: &mut Vec<CBmw128>,
) {
    emitted.clear();
    for (&t, &raw_dl) in tf.iter().zip(dl.iter()) {
        let d = if field_length_unknown { 0 } else { raw_dl };
        if *cur_in == 0 {
            *cur = CBmw128 {
                max_tf: t,
                flags: 0,
                min_dl: d,
            };
        } else {
            if t > cur.max_tf {
                cur.max_tf = t;
            }
            if d < cur.min_dl {
                cur.min_dl = d;
            }
        }
        *cur_in += 1;
        if *cur_in == SIFT_BMW128_SIZE as u32 {
            emitted.push(*cur);
            *cur_in = 0;
        }
    }
}

pub(crate) struct GroupScoreArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub(crate) keys: &'a0 [u64],
    pub(crate) tf: &'a1 [u8],
    pub(crate) bound: &'a2 [u8],
    pub(crate) i: usize,
    pub(crate) fmt11: bool,
    pub(crate) gidx: u32,
    pub(crate) nib_io: &'a3 mut u32,
    pub(crate) esc_io: &'a4 mut u32,
    pub(crate) gs_out: &'a5 mut CGroupScore,
    pub(crate) row_out: &'a6 mut [u8; SIFT_BLKS_PER_SB],
    pub(crate) ckpt_out: &'a7 mut CTfCkpt,
    pub(crate) has_ckpt_out: &'a8 mut bool,
}
/// Computes one superblock group's score, optional 16-byte block-bound row, and optional
/// Format 11 TF checkpoint starting at index `i`.
pub(crate) fn group_score(
    GroupScoreArgs {
        keys,
        tf,
        bound,
        i,
        fmt11,
        gidx,
        nib_io,
        esc_io,
        gs_out,
        row_out,
        ckpt_out,
        has_ckpt_out,
    }: GroupScoreArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> (usize, bool) {
    let mut blk = [0u8; SIFT_BLKS_PER_SB];
    let mut blk_mask = 0u16;
    let mut tf1 = true;
    let g0 = tid_gid(keys[i]);
    let mut nib = *nib_io;
    let mut esc = *esc_io;
    let nib_base = nib;
    let esc_base = esc;

    let mut k = i;
    while k < keys.len() && tid_gid(keys[k]) == g0 {
        let key = keys[k];
        let b = ((tid_blk(key) & ((SIFT_GROUP_PAGES as u32) - 1)) >> SIFT_BLK_SHIFT) as usize;
        blk_mask |= 1u16 << b;
        let bd = bound[k];
        if bd > blk[b] {
            blk[b] = bd;
        }
        let t = tf[k];
        if t > 1 {
            tf1 = false;
            nib += 1;
            esc += u32::from(t >= 17);
        }
        k += 1;
    }
    *nib_io = nib;
    *esc_io = esc;

    let cnt = k - i;
    let max_bound = blk.iter().copied().max().unwrap_or(0);
    let mut flags = if tf1 { SIFT_GS_ALL_TF1 } else { 0 };
    let mut has_ckpt = false;

    if fmt11 && !tf1 && cnt >= SIFT_TF_CKPT_MIN {
        let r = [cnt / 4, cnt / 2, (3 * cnt) / 4];
        let mut nr = 0u32;
        let mut er = 0u32;
        let mut ci = 0usize;
        let mut ck = CTfCkpt {
            group_idx: gidx,
            ..CTfCkpt::default()
        };
        flags |= SIFT_GS_TF_CKPT;
        for m in 0..r[2] {
            let t = tf[i + m];
            if t > 1 {
                nr += 1;
                er += u32::from(t >= 17);
            }
            while ci < 3 && m + 1 == r[ci] {
                ck.nib_rel[ci] = put_u24(nr);
                ck.esc_rel[ci] = put_u24(er);
                ci += 1;
            }
        }
        *ckpt_out = ck;
        has_ckpt = true;
    }
    *has_ckpt_out = has_ckpt;

    let has_row = cnt >= SIFT_BLKBOUND_MIN;
    if has_row {
        flags |= SIFT_GS_BLKBOUND;
        *row_out = blk;
    }
    *gs_out = CGroupScore {
        nib_base,
        esc_base,
        bound: max_bound,
        flags,
        blk_mask: if fmt11 { blk_mask } else { 0 },
    };
    (k, has_row)
}

/// Counts superblock groups, block-bound rows, and Format 11 dense TF checkpoints.
#[must_use]
pub(crate) fn count_groups(keys: &[u64], tf: &[u8], fmt11: bool) -> (u32, u32, u32) {
    let mut ng = 0u32;
    let mut nrows = 0u32;
    let mut ntf = 0u32;
    let mut i = 0usize;
    while i < keys.len() {
        let g0 = tid_gid(keys[i]);
        let mut tf1 = true;
        let mut j = i;
        while j < keys.len() && tid_gid(keys[j]) == g0 {
            if tf[j] > 1 {
                tf1 = false;
            }
            j += 1;
        }
        let cnt = j - i;
        if cnt >= SIFT_BLKBOUND_MIN {
            nrows += 1;
        }
        if fmt11 && !tf1 && cnt >= SIFT_TF_CKPT_MIN {
            ntf += 1;
        }
        ng += 1;
        i = j;
    }
    (ng, nrows, ntf)
}

pub(crate) struct FillGroupsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) keys: &'a0 [u64],
    pub(crate) tf: &'a1 [u8],
    pub(crate) bound: &'a2 [u8],
    pub(crate) fmt11: bool,
    pub(crate) gs_out: &'a3 mut [CGroupScore],
    pub(crate) rows_out: &'a4 mut [u8],
    pub(crate) windir_out: Option<&'a5 mut [CWinDirEnt]>,
    pub(crate) ckpts_out: Option<&'a6 mut [CTfCkpt]>,
}
/// Fills group scores, block-bound rows, optional Format 11 window directory, and TF checkpoints.
pub(crate) fn fill_groups(
    FillGroupsArgs {
        keys,
        tf,
        bound,
        fmt11,
        gs_out,
        rows_out,
        mut windir_out,
        mut ckpts_out,
    }: FillGroupsArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    let mut nib = 0u32;
    let mut esc = 0u32;
    let mut nrows = 0usize;
    let mut nckpts = 0usize;
    let mut nwin = 0usize;
    let mut win_in = 0usize;
    let mut win_row_prefix = 0u32;
    let mut win_last_gid = 0u32;
    let mut win_max_bound = 0u8;
    let mut i = 0usize;
    let mut g = 0usize;

    while i < keys.len() {
        if windir_out.is_some() && win_in == 0 {
            win_row_prefix = nrows as u32;
            win_max_bound = 0;
        }
        let mut row = [0u8; SIFT_BLKS_PER_SB];
        let mut ckpt = CTfCkpt::default();
        let mut has_ckpt = false;
        let (j, has_row) = group_score(GroupScoreArgs {
            keys,
            tf,
            bound,
            i,
            fmt11,
            gidx: g as u32,
            nib_io: &mut nib,
            esc_io: &mut esc,
            gs_out: &mut gs_out[g],
            row_out: &mut row,
            ckpt_out: &mut ckpt,
            has_ckpt_out: &mut has_ckpt,
        });
        if has_row {
            let off = nrows * SIFT_BLKS_PER_SB;
            rows_out[off..off + SIFT_BLKS_PER_SB].copy_from_slice(&row);
            nrows += 1;
        }
        if has_ckpt && let Some(ref mut ck) = ckpts_out {
            ck[nckpts] = ckpt;
            nckpts += 1;
        }
        if let Some(ref mut wd) = windir_out {
            win_last_gid = tid_gid(keys[i]);
            let gb = gs_out[g].bound;
            if gb > win_max_bound {
                win_max_bound = gb;
            }
            win_in += 1;
            if win_in == SIFT_POST_WINDOW {
                wd[nwin] = CWinDirEnt {
                    last_gid: put_u24(win_last_gid),
                    max_bound: win_max_bound,
                    row_prefix: win_row_prefix,
                };
                nwin += 1;
                win_in = 0;
            }
        }
        i = j;
        g += 1;
    }
    if let Some(wd) = windir_out
        && win_in > 0
    {
        wd[nwin] = CWinDirEnt {
            last_gid: put_u24(win_last_gid),
            max_bound: win_max_bound,
            row_prefix: win_row_prefix,
        };
    }
}

/// Encodes a LIST codec blob and Format 11 `CListRestart` records into caller buffers.
pub(crate) fn encode_list_restarts(
    keys: &[u64],
    tf: &[u8],
    out: &mut [u8],
    restarts: &mut [u8],
) -> u64 {
    let n = keys.len() as u32;
    let mut maxoff = 1u32;
    for &k in keys {
        let off = tid_off(k);
        if off > maxoff {
            maxoff = off;
        }
    }
    let mut enc = ListEncoder::default();
    let mut codec_buf = Vec::new();
    let mut off = enc.write_head(n, maxoff, &mut codec_buf) as u64;
    let mut nib = 0u32;
    let mut esc = 0u32;
    let mut b = 0u32;
    let mut ri = 0usize;
    let mut i = 0usize;
    while i < keys.len() {
        let k = (keys.len() - i).min(SIFT_LIST_BLOCK);
        if b > 0 && b.is_multiple_of(SIFT_LIST_RESTART_BLOCKS as u32) {
            let rec_off = ri * 24;
            restarts[rec_off..rec_off + 8].copy_from_slice(&off.to_le_bytes());
            restarts[rec_off + 8..rec_off + 16].copy_from_slice(&enc.prev.to_le_bytes());
            restarts[rec_off + 16..rec_off + 20].copy_from_slice(&nib.to_le_bytes());
            restarts[rec_off + 20..rec_off + 24].copy_from_slice(&esc.to_le_bytes());
            ri += 1;
        }
        off += enc.write_block(&keys[i..i + k], &mut codec_buf) as u64;
        for &t in &tf[i..i + k] {
            if t > 1 {
                nib += 1;
                esc += u32::from(t >= 17);
            }
        }
        i += SIFT_LIST_BLOCK;
        b += 1;
    }
    out[..codec_buf.len()].copy_from_slice(&codec_buf);
    off
}

/// Decides whether GROUPED is within 10% of LIST (sidecar included) and returns `(pays, ng, nrows, ntf_ckpts)`.
#[must_use]
pub(crate) fn grouped_pays(
    keys: &[u64],
    tf: &[u8],
    fmt11: bool,
    ctype: ContainerType,
) -> (bool, u32, u32, u32) {
    let (ng, nrows, ntf) = count_groups(keys, tf, fmt11);
    let n = keys.len();
    if n < SIFT_GROUPED_MIN_DF {
        return (true, ng, nrows, ntf);
    }
    let gopts = EncodeOpts {
        kind: Some(BlobKind::Grouped),
        ctype,
        bias: 0.0,
        store_tf: false,
        poff64: false,
    };
    let lopts = EncodeOpts {
        kind: Some(BlobKind::List),
        ctype,
        bias: 0.0,
        store_tf: false,
        poff64: false,
    };
    let mut gbytes = encode_blob_size(keys, None, &gopts) as u64
        + u64::from(ng) * 12
        + u64::from(nrows) * (SIFT_BLKS_PER_SB as u64);
    let mut lbytes = encode_blob_size(keys, None, &lopts) as u64;
    if fmt11 {
        let nwin = (ng as u64).div_ceil(SIFT_POST_WINDOW as u64);
        gbytes += 8 + nwin * 8 + u64::from(ntf) * 24;
        lbytes += (list_restart_count(n as u32) as u64) * 24;
    }
    (grouped_pays_ratio(gbytes, lbytes), ng, nrows, ntf)
}

#[derive(Debug)]
pub struct PlanEncodeArgs<'a0, 'a1> {
    pub keys: &'a0 [u64],
    pub tf: &'a1 [u8],
    pub nnib: u32,
    pub nesc: u32,
    pub grouped_min: u32,
    pub ctype: ContainerType,
    pub fmt64: bool,
    pub fmt11: bool,
    pub haspos: bool,
    pub posblk: bool,
    pub poslen: u64,
}
/// Computes the exact layout plan for in-memory `postw_encode`.
#[must_use]
pub fn plan_encode(
    PlanEncodeArgs {
        keys,
        tf,
        nnib,
        nesc,
        grouped_min,
        ctype,
        fmt64,
        fmt11,
        haspos,
        posblk,
        poslen,
    }: PlanEncodeArgs<'_, '_>,
) -> PostwEncodePlan {
    let n = keys.len() as u32;
    let mut flags = if nnib == 0 { SIFT_TERM_ALL_TF1 } else { 0 };
    let (mut ng, mut nrows, mut ntf_ckpts) = (0u32, 0u32, 0u32);
    let is_grouped = if n >= grouped_min {
        let (pays, g, r, c) = grouped_pays(keys, tf, fmt11, ctype);
        if pays {
            ng = g;
            nrows = r;
            ntf_ckpts = c;
            true
        } else {
            false
        }
    } else {
        false
    };
    let is_list = !is_grouped;
    if is_list {
        flags |= SIFT_TERM_SPARSE;
    }
    let mut opts = EncodeOpts {
        kind: Some(if is_list {
            BlobKind::List
        } else {
            BlobKind::Grouped
        }),
        ctype,
        bias: 0.0,
        store_tf: false,
        poff64: false,
    };
    let mut clen = encode_blob_size(keys, None, &opts) as u64;
    let mut poff64 = false;
    if !is_list && fmt64 && clen > u64::from(u32::MAX) {
        opts.poff64 = true;
        poff64 = true;
        clen = encode_blob_size(keys, None, &opts) as u64;
    }
    if fmt64 && (n as usize) >= SIFT_BMW128_SIZE {
        flags |= SIFT_TERM_BMW128;
    }
    if fmt11 {
        flags |= SIFT_TERM_FMT11;
    }
    let nbmw = if (flags & SIFT_TERM_BMW128) != 0 {
        u64::from(n).div_ceil(SIFT_BMW128_SIZE as u64)
    } else {
        0
    };
    let ckpt_sz: u64 = if fmt64 { 8 } else { 4 };
    let nwin = if fmt11 && ng > 0 {
        u64::from(ng).div_ceil(SIFT_POST_WINDOW as u64)
    } else {
        0
    };
    let nlr = if fmt11 && is_list {
        list_restart_count(n) as u64
    } else {
        0
    };
    let fmt11_side = if ng > 0 && fmt11 {
        8 + nwin * 8 + u64::from(ntf_ckpts) * 24
    } else {
        nlr * 24
    };
    let tf_side = if nnib > 0 {
        u64::from(n).div_ceil(8) + u64::from(nnib).div_ceil(2) + u64::from(nesc)
    } else {
        0
    };
    let side = fmt11_side
        + u64::from(ng) * 12
        + u64::from(nrows) * (SIFT_BLKS_PER_SB as u64)
        + nbmw * 4
        + tf_side;
    let mut total = if side > 0 { align4(clen) + side } else { clen };
    let mut posoff = 0u64;
    let mut nck = 0u64;
    if haspos {
        posoff = total;
        nck = u64::from(n).div_ceil(SIFT_POS_EVERY) * ckpt_sz;
        total += nck + poslen;
        flags |= SIFT_TERM_POS
            | if posblk { SIFT_TERM_POS2 } else { 0 }
            | if fmt64 { SIFT_TERM_POS64 } else { 0 };
    }
    PostwEncodePlan {
        ng,
        nrows,
        ntf_ckpts,
        nlr,
        nbmw,
        nck,
        clen,
        side,
        total,
        posoff,
        flags,
        is_list,
        poff64,
    }
}

#[derive(Debug)]
pub struct EncodeBlobIntoArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub plan: &'a0 PostwEncodePlan,
    pub keys: &'a1 [u64],
    pub tf: &'a2 [u8],
    pub bound: &'a3 [u8],
    pub nnib: u32,
    pub ctype: ContainerType,
    pub fmt64: bool,
    pub fmt11: bool,
    pub bmw: &'a4 [CBmw128],
    pub bmw_cur: CBmw128,
    pub bmw_in: u32,
    pub haspos: bool,
    pub ckpt: &'a5 [u64],
    pub pos: &'a6 [u8],
    pub out: &'a7 mut [u8],
}
/// Encodes the complete in-memory posting blob into zeroed `out[..plan.total]`.
/// Returns `true` iff encoded codec length matches `plan.clen`.
pub fn encode_blob_into(
    EncodeBlobIntoArgs {
        plan,
        keys,
        tf,
        bound,
        nnib,
        ctype,
        fmt64,
        fmt11,
        bmw,
        bmw_cur,
        bmw_in,
        haspos,
        ckpt,
        pos,
        out,
    }: EncodeBlobIntoArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    let n = keys.len();
    let aligned = align4(plan.clen) as usize;
    if plan.nlr > 0 {
        let (codec_out, rest) = out.split_at_mut(aligned);
        let written = encode_list_restarts(keys, tf, codec_out, rest);
        if written != plan.clen {
            return false;
        }
    } else {
        let opts = EncodeOpts {
            kind: Some(if plan.is_list {
                BlobKind::List
            } else {
                BlobKind::Grouped
            }),
            ctype,
            bias: 0.0,
            store_tf: false,
            poff64: plan.poff64,
        };
        let codec = encode_blob(keys, None, None, &opts);
        if (codec.len() as u64) != plan.clen {
            return false;
        }
        out[..codec.len()].copy_from_slice(&codec);
    }

    if plan.side > 0 {
        let mut p = aligned;
        if plan.ng > 0 {
            let ng = plan.ng as usize;
            let nrows = plan.nrows as usize;
            let ntf = plan.ntf_ckpts as usize;
            let nwin = if fmt11 {
                ng.div_ceil(SIFT_POST_WINDOW)
            } else {
                0
            };
            let mut gs_vec = vec![CGroupScore::default(); ng];
            let mut rows_vec = vec![0u8; nrows * SIFT_BLKS_PER_SB];
            let mut wd_vec = vec![CWinDirEnt::default(); nwin];
            let mut ck_vec = vec![CTfCkpt::default(); ntf];
            fill_groups(FillGroupsArgs {
                keys,
                tf,
                bound,
                fmt11,
                gs_out: &mut gs_vec,
                rows_out: &mut rows_vec,
                windir_out: if fmt11 { Some(&mut wd_vec) } else { None },
                ckpts_out: if fmt11 && ntf > 0 {
                    Some(&mut ck_vec)
                } else {
                    None
                },
            });
            if fmt11 {
                out[p..p + 4].copy_from_slice(&plan.nrows.to_le_bytes());
                out[p + 4..p + 8].copy_from_slice(&plan.ntf_ckpts.to_le_bytes());
                p += 8;
                for wd in &wd_vec {
                    out[p..p + 3].copy_from_slice(&wd.last_gid);
                    out[p + 3] = wd.max_bound;
                    out[p + 4..p + 8].copy_from_slice(&wd.row_prefix.to_le_bytes());
                    p += 8;
                }
            }
            for gs in &gs_vec {
                out[p..p + 4].copy_from_slice(&gs.nib_base.to_le_bytes());
                out[p + 4..p + 8].copy_from_slice(&gs.esc_base.to_le_bytes());
                out[p + 8] = gs.bound;
                out[p + 9] = gs.flags;
                out[p + 10..p + 12].copy_from_slice(&gs.blk_mask.to_le_bytes());
                p += 12;
            }
            out[p..p + rows_vec.len()].copy_from_slice(&rows_vec);
            p += rows_vec.len();
            if fmt11 {
                for ck in &ck_vec {
                    out[p..p + 4].copy_from_slice(&ck.group_idx.to_le_bytes());
                    for k in 0..3 {
                        out[p + 4 + k * 3..p + 7 + k * 3].copy_from_slice(&ck.nib_rel[k]);
                    }
                    for k in 0..3 {
                        out[p + 13 + k * 3..p + 16 + k * 3].copy_from_slice(&ck.esc_rel[k]);
                    }
                    out[p + 22..p + 24].copy_from_slice(&ck.reserved.to_le_bytes());
                    p += 24;
                }
            }
        } else if plan.nlr > 0 {
            p += (plan.nlr as usize) * 24;
        }
        if plan.nbmw > 0 {
            for b in bmw {
                out[p] = b.max_tf;
                out[p + 1] = b.flags;
                out[p + 2..p + 4].copy_from_slice(&b.min_dl.to_le_bytes());
                p += 4;
            }
            if bmw_in > 0 {
                out[p] = bmw_cur.max_tf;
                out[p + 1] = bmw_cur.flags;
                out[p + 2..p + 4].copy_from_slice(&bmw_cur.min_dl.to_le_bytes());
                p += 4;
            }
        }
        if nnib > 0 {
            let l1_len = n.div_ceil(8);
            let nib_len = (nnib as usize).div_ceil(2);
            let (l1_s, rem) = out[p..].split_at_mut(l1_len);
            let (nib_s, esc_s) = rem.split_at_mut(nib_len);
            let (mut r, mut nb, mut es) = (0u32, 0u32, 0u32);
            tf_encode_slice(l1_s, nib_s, esc_s, &mut r, &mut nb, &mut es, tf);
        }
    }

    if haspos {
        let poff = plan.posoff as usize;
        let nck_bytes = plan.nck as usize;
        let nc = n.div_ceil(SIFT_POS_EVERY as usize);
        if fmt64 {
            for (i, &c) in ckpt.iter().take(nc).enumerate() {
                out[poff + i * 8..poff + (i + 1) * 8].copy_from_slice(&c.to_le_bytes());
            }
        } else {
            for (i, &c) in ckpt.iter().take(nc).enumerate() {
                out[poff + i * 4..poff + (i + 1) * 4].copy_from_slice(&(c as u32).to_le_bytes());
            }
        }
        out[poff + nck_bytes..poff + nck_bytes + pos.len()].copy_from_slice(pos);
    }
    true
}

/// Computes `PostwSpoolPlan` for `postw_spool_end`.
#[must_use]
pub(crate) fn plan_spool_end(
    writer: &super::postw_driver::PostwDriver,
    spool: &super::postw_driver::TermSpoolState,
    npayload: u64,
    lbytes: u64,
) -> PostwSpoolPlan {
    let super::postw_driver::TermSpoolState {
        nstaged: n,
        ng,
        nrows,
        ntf_ckpts,
        nnib,
        nesc,
        ..
    } = *spool;
    let super::postw_driver::PostwDriver {
        grouped_min,
        fmt64,
        fmt11,
        haspos,
        posblk,
        ..
    } = *writer;
    let poslen = writer.poslen as u64;
    let mut flags = if nnib == 0 { SIFT_TERM_ALL_TF1 } else { 0 };
    let nbmw = if fmt64 && n >= SIFT_BMW128_SIZE as u64 {
        flags |= SIFT_TERM_BMW128;
        n.div_ceil(SIFT_BMW128_SIZE as u64)
    } else {
        0
    };
    if fmt11 {
        flags |= SIFT_TERM_FMT11;
    }
    let mut side = nbmw * 4
        + if nnib > 0 {
            n.div_ceil(8) + u64::from(nnib).div_ceil(2) + u64::from(nesc)
        } else {
            0
        };
    let mut gbytes = u64::from(ng) * 12 + u64::from(nrows) * (SIFT_BLKS_PER_SB as u64);
    if fmt11 && ng > 0 {
        let nwin = u64::from(ng).div_ceil(SIFT_POST_WINDOW as u64);
        gbytes += 8 + nwin * 8 + u64::from(ntf_ckpts) * 24;
    }
    let list = if n >= u64::from(grouped_min) {
        let lside = if fmt11 {
            (list_restart_count(n as u32) as u64) * 24
        } else {
            0
        };
        lbytes != 0
            && !grouped_pays_ratio(
                crate::bitmap::grouped_table_bytes(ng, false) as u64 + npayload + gbytes,
                lbytes + lside,
            )
    } else {
        true
    };
    let poff64 = fmt64 && npayload > u64::from(u32::MAX);
    if list {
        flags |= SIFT_TERM_SPARSE;
    }
    let nlr = if list && fmt11 {
        list_restart_count(n as u32) as u64
    } else {
        0
    };
    let clen = if list {
        lbytes
    } else {
        crate::bitmap::grouped_table_bytes(ng, poff64) as u64 + npayload
    };
    if nlr > 0 {
        side += nlr * 24;
    }
    let mut total = if list {
        if side > 0 { align4(clen) + side } else { clen }
    } else {
        align4(clen) + gbytes + side
    };
    let posoff = total;
    if haspos {
        let ckpt_sz: u64 = if fmt64 { 8 } else { 4 };
        let nck = n.div_ceil(SIFT_POS_EVERY);
        total += nck * ckpt_sz + poslen;
        flags |= SIFT_TERM_POS
            | if posblk { SIFT_TERM_POS2 } else { 0 }
            | if fmt64 { SIFT_TERM_POS64 } else { 0 };
    }
    PostwSpoolPlan {
        clen,
        side,
        gbytes,
        total,
        posoff,
        nbmw,
        nlr,
        flags,
        is_list: list,
        poff64,
    }
}

/// Scans `tf[..upto]` at base rank `nstaged`, appending `(nib, esc)` pairs at each
/// `SIFT_LIST_RESTART_STEP` boundary into `out_pairs` and updating `(nib_io, esc_io)`.
pub(crate) fn stage_list_tf_restarts(
    nstaged: u64,
    tf: &[u8],
    nib_io: &mut u32,
    esc_io: &mut u32,
    out_pairs: &mut Vec<[u32; 2]>,
) {
    out_pairs.clear();
    let step = SIFT_LIST_RESTART_STEP as u64;
    for (i, &t) in tf.iter().enumerate() {
        let rank = nstaged + (i as u64);
        if rank > 0 && rank.is_multiple_of(step) {
            out_pairs.push([*nib_io, *esc_io]);
        }
        if t > 1 {
            *nib_io += 1;
            *esc_io += u32::from(t >= 17);
        }
    }
}

/// Returns `true` iff any byte in `tf` exceeds `1`.
#[must_use]
pub(crate) fn tf_above_one(tf: &[u8]) -> bool {
    tf.iter().any(|&v| v > 1)
}
