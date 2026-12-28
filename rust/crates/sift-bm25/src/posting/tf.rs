#![forbid(unsafe_code)]

//! Safe TF stream bit-counting, checkpoint/restart seeking, bound expansion,
//! and exhaustive `sift_post_check` verification drained from
//! `src/bm25/posting/{tf.h,window.h}`.

use crate::SIFT_BLKS_PER_SB;
use crate::dict::{
    SIFT_TERM_ALL_TF1, SIFT_TERM_FMT11, SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_SPARSE,
};
use crate::posting::postw_logic::{CGroupScore, CListRestart, CTfCkpt, CWinDirEnt};
use crate::posting::postw_spool_driver::SIFT_F_POFF64;
use crate::posting::{
    SIFT_GS_ALL_TF1, SIFT_GS_BLKBOUND, SIFT_GS_TF_CKPT, SIFT_LIST_RESTART_STEP, SIFT_POST_WINDOW,
};
use crate::varint::get_u24;
use sift_abi::bytes::u32_at;

/// C-ABI mirror of `SiftTfPos` (`src/bm25/query/query.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CTfPos {
    pub rank: u32,
    pub nib: u32,
    pub esc: u32,
}

/// C-ABI mirror of `SiftGroupBounds` (`src/bm25/posting/posting.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CGroupBounds {
    pub gid: u32,
    pub bound: u8,
    pub blk_bound: [u8; SIFT_BLKS_PER_SB],
}

#[inline]
fn nibble(nib: &[u8], i: usize) -> u8 {
    (nib[i >> 1] >> ((i & 1) * 4)) & 15
}

/// Counts escape nibbles (value 15) among `n` nibbles starting at nibble index `a`.
#[must_use]
pub fn escapes_from(nib: &[u8], mut a: u32, mut n: u32) -> u32 {
    let mut esc = 0u32;
    if (a & 1) != 0 && n > 0 {
        if ((nib[(a >> 1) as usize] >> 4) & 15) == 15 {
            esc += 1;
        }
        a += 1;
        n -= 1;
    }
    let slice = &nib[(a >> 1) as usize..];
    let mut i = 0usize;
    let nu = n as usize;
    while i + 16 <= nu {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&slice[i / 2..i / 2 + 8]);
        let mut w = u64::from_le_bytes(raw);
        w &= w >> 1;
        w &= w >> 2;
        esc += (w & 0x1111_1111_1111_1111).count_ones();
        i += 16;
    }
    while i < nu {
        if nibble(slice, i) == 15 {
            esc += 1;
        }
        i += 1;
    }
    esc
}

/// Counts set bits among `n` bits of `l1` starting at bit `r`.
#[must_use]
pub fn l1_count(l1: &[u8], mut r: u32, mut n: u32) -> u32 {
    let mut cnt = 0u32;
    let rem = r & 7;
    if rem != 0 {
        let head = (8 - rem).min(n);
        let mask = ((1u32 << head) - 1) as u8;
        cnt += ((l1[(r >> 3) as usize] >> rem) & mask).count_ones();
        r += head;
        n -= head;
    }
    let full = (n >> 3) as usize;
    let start = (r >> 3) as usize;
    for &b in &l1[start..start + full] {
        cnt += b.count_ones();
    }
    let tail = n & 7;
    if tail != 0 {
        let mask = ((1u32 << tail) - 1) as u8;
        cnt += (l1[((r + n) >> 3) as usize] & mask).count_ones();
    }
    cnt
}

/// Binary searches `ckpts` for `group_idx == gidx`.
#[must_use]
pub(crate) fn tf_ckpt_find(ckpts: &[CTfCkpt], gidx: u32) -> Option<CTfCkpt> {
    if ckpts.is_empty() {
        return None;
    }
    if (gidx as usize) < ckpts.len() && ckpts[gidx as usize].group_idx == gidx {
        return Some(ckpts[gidx as usize]);
    }
    let idx = ckpts.partition_point(|c| c.group_idx < gidx);
    if idx < ckpts.len() && ckpts[idx].group_idx == gidx {
        Some(ckpts[idx])
    } else {
        None
    }
}

/// Seeks a resident LIST TF stream to rank `r`, using Format 11 `restarts` if closer than `next`.
/// Returns `Ok(pos)` or `Err(1)` if L1 counts exceed `nnib`.
pub fn list_tf_seek(
    next: CTfPos,
    r: u32,
    restarts: &[CListRestart],
    l1: &[u8],
    nib: &[u8],
    nnib: u32,
) -> Result<CTfPos, i32> {
    let mut pos = if next.rank <= r {
        next
    } else {
        CTfPos::default()
    };
    let step = SIFT_LIST_RESTART_STEP as u32;
    if !restarts.is_empty() && r >= step {
        let ri = ((r / step) - 1).min((restarts.len() - 1) as u32);
        let rr = (ri + 1) * step;
        if rr > pos.rank {
            let rec = restarts[ri as usize];
            pos = CTfPos {
                rank: rr,
                nib: rec.nib_base,
                esc: rec.esc_base,
            };
        }
    }
    if r > pos.rank {
        let skip = l1_count(l1, pos.rank, r - pos.rank);
        if pos.nib > nnib || skip > nnib - pos.nib {
            return Err(1);
        }
        pos.esc += escapes_from(nib, pos.nib, skip);
        pos.rank = r;
        pos.nib += skip;
    }
    Ok(pos)
}

/// Validates that `n` postings from `pos` have valid nibble and escape slices inside the blob.
/// Returns `0` = ok, `1` = past nibbles, `2` = nibbles overrun, `3` = escapes overrun.
#[must_use]
pub fn tf_check_bounds(l1: &[u8], nib: &[u8], nnib: u32, elen: u64, pos: CTfPos, n: u32) -> i32 {
    if pos.nib > nnib {
        return 1;
    }
    let nn = l1_count(l1, pos.rank, n);
    if nn > nnib - pos.nib {
        return 2;
    }
    if u64::from(pos.esc) > elen
        || (u64::from(nn) > elen - u64::from(pos.esc)
            && u64::from(escapes_from(nib, pos.nib, nn)) > elen - u64::from(pos.esc))
    {
        return 3;
    }
    0
}

#[derive(Debug)]
pub struct GroupedBlockTfSeekArgs<'a0, 'a1, 'a2, 'a3> {
    pub base: u32,
    pub n: u32,
    pub blk_rank: u32,
    pub gs: &'a0 CGroupScore,
    pub gidx: u32,
    pub ckpts: &'a1 [CTfCkpt],
    pub l1: &'a2 [u8],
    pub nib: &'a3 [u8],
    pub nnib: u32,
}
/// Seeks inside a resident GROUPED TF stream to `(base + blk_rank)` using optional Format 11
/// dense TF checkpoints (`sift_post_block_tf`).
pub fn grouped_block_tf_seek(
    GroupedBlockTfSeekArgs {
        base,
        n,
        blk_rank,
        gs,
        gidx,
        ckpts,
        l1,
        nib,
        nnib,
    }: GroupedBlockTfSeekArgs<'_, '_, '_, '_>,
) -> Result<CTfPos, i32> {
    let mut start_r = 0u32;
    let mut pos = CTfPos {
        rank: base,
        nib: gs.nib_base,
        esc: gs.esc_base,
    };
    if blk_rank > 0
        && (gs.flags & SIFT_GS_TF_CKPT) != 0
        && !ckpts.is_empty()
        && let Some(ck) = tf_ckpt_find(ckpts, gidx)
    {
        let cr = [n / 4, n / 2, (3 * n) / 4];
        for ci in (0..3).rev() {
            if blk_rank >= cr[ci] {
                start_r = cr[ci];
                pos.rank = base + start_r;
                pos.nib = gs.nib_base + get_u24(ck.nib_rel[ci]);
                pos.esc = gs.esc_base + get_u24(ck.esc_rel[ci]);
                break;
            }
        }
    }
    if blk_rank > start_r {
        let skip = l1_count(l1, pos.rank, blk_rank - start_r);
        if pos.nib > nnib || skip > nnib - pos.nib {
            return Err(1);
        }
        pos.esc += escapes_from(nib, pos.nib, skip);
        pos.rank += blk_rank - start_r;
        pos.nib += skip;
    }
    Ok(pos)
}

/// Binary searches resident `restarts` for `tkey`, returning `Ok(Some((codec_off, prev_key, rr)))`
/// if a restart ahead of `cur_i` applies, `Ok(None)` if no jump, or `Err(())` on corrupt `codec_off`.
pub fn list_restart_seek_plan(
    restarts: &[CListRestart],
    tkey: u64,
    cur_i: u32,
    codec_len: u64,
) -> Result<Option<(u64, u64, u32)>, i32> {
    if restarts.is_empty() {
        return Ok(None);
    }
    let lo = restarts.partition_point(|rec| rec.prev_key < tkey);
    if lo == 0 {
        return Ok(None);
    }
    let r = lo - 1;
    let rr = ((r as u32) + 1) * (SIFT_LIST_RESTART_STEP as u32);
    if rr <= cur_i {
        return Ok(None);
    }
    let rec = restarts[r];
    if rec.codec_off > codec_len {
        return Err(-1);
    }
    Ok(Some((rec.codec_off, rec.prev_key, rr)))
}

/// Expands compact `SiftGroupScore` + `blkrows` into `CGroupBounds[..keys.len()]` (`window.h:expand_bounds`).
pub fn expand_bounds(keys: &[u32], score: &[CGroupScore], rows: &[u8], out: &mut [CGroupBounds]) {
    let mut row_off = 0usize;
    for j in 0..keys.len() {
        let sc = &score[j];
        let b = &mut out[j];
        b.gid = keys[j] >> 8;
        b.bound = sc.bound;
        if (sc.flags & SIFT_GS_BLKBOUND) != 0 {
            b.blk_bound
                .copy_from_slice(&rows[row_off..row_off + SIFT_BLKS_PER_SB]);
            row_off += SIFT_BLKS_PER_SB;
        } else if sc.blk_mask != 0 {
            let mask = sc.blk_mask;
            for k in 0..SIFT_BLKS_PER_SB {
                b.blk_bound[k] = if (mask & (1u16 << k)) != 0 {
                    b.bound
                } else {
                    0
                };
            }
        } else {
            b.blk_bound.fill(b.bound);
        }
    }
}

#[derive(Debug)]
pub struct PostCheckMemArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub df: u32,
    pub flags: u8,
    pub nnib: u32,
    pub codec_len: u64,
    pub inline_keys: &'a0 [u64],
    pub inline_tf: &'a1 [u8],
    pub blob: Option<&'a2 [u8]>,
    pub ng: u32,
    pub gs: Option<&'a3 [CGroupScore]>,
    pub blkrows: &'a4 [u8],
    pub tf_ckpts: &'a5 [CTfCkpt],
    pub windir: &'a6 [CWinDirEnt],
    pub list_restarts: &'a7 [CListRestart],
    pub l1_off: Option<usize>,
    pub nib_off: Option<usize>,
    pub esc_off: Option<usize>,
}
/// Exhaustively validates an in-memory posting cursor's sidecars, TF streams,
/// Format 11 window directory, dense TF checkpoints, and LIST restart records
/// (`tf.h:sift_post_check`).
#[must_use]
pub fn post_check_mem(
    PostCheckMemArgs {
        df,
        flags,
        nnib,
        codec_len,
        inline_keys,
        inline_tf,
        blob,
        ng,
        gs,
        blkrows,
        tf_ckpts,
        windir,
        list_restarts,
        l1_off,
        nib_off,
        esc_off,
    }: PostCheckMemArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    let all_tf1 = (flags & SIFT_TERM_ALL_TF1) != 0;
    let fmt11 = (flags & SIFT_TERM_FMT11) != 0;

    let Some(blob) = blob else {
        for i in 0..(df as usize) {
            if inline_tf[i] == 0
                || (i > 0 && inline_keys[i] <= inline_keys[i - 1])
                || (all_tf1 && inline_tf[i] != 1)
            {
                return false;
            }
        }
        return true;
    };

    if all_tf1 {
        if nnib != 0 || l1_off.is_some_and(|o| o != blob.len()) {
            return false;
        }
    } else if l1_off.is_none() || nnib == 0 {
        return false;
    }

    let l1 = l1_off.and_then(|o| blob.get(o..)).unwrap_or(&[]);
    let nib_s = nib_off.and_then(|o| blob.get(o..)).unwrap_or(&[]);
    let esc_base_off = esc_off.unwrap_or(blob.len());

    let mut base_off = 0usize;
    if let Some(gs_s) = gs {
        if blob.len() < 12 || u32_at(blob, 8) != ng {
            return false;
        }
        let poff64 = ((blob[0] >> 4) & SIFT_F_POFF64) != 0;
        let ng_u = ng as usize;
        base_off = 12 + 4 * if poff64 { ng_u } else { 2 * ng_u + 1 };
        let _ = gs_s;
    }

    let mut nib = 0u32;
    let mut esc = 0u32;
    let mut row_i = 0usize;
    let mut ck_i = 0usize;
    let mut r = 0u32;
    let groups = ng.max(1) as usize;

    for g in 0..groups {
        let hi = if gs.is_some() {
            u32_at(blob, base_off + (g + 1) * 4)
        } else {
            df
        };
        let gstart = r;
        let gnib = nib;
        let mut tf1 = true;

        if let Some(gs_s) = gs {
            let bg = u32_at(blob, base_off + g * 4);
            if bg != r || hi > df || gs_s[g].nib_base != nib || gs_s[g].esc_base != esc {
                return false;
            }
            if fmt11 {
                if gs_s[g].blk_mask == 0 {
                    return false;
                }
                if (gs_s[g].flags & SIFT_GS_BLKBOUND) != 0 {
                    let brow = &blkrows[row_i * SIFT_BLKS_PER_SB..(row_i + 1) * SIFT_BLKS_PER_SB];
                    for (b, &bv) in brow.iter().enumerate() {
                        if (bv != 0) != ((gs_s[g].blk_mask & (1u16 << b)) != 0) {
                            return false;
                        }
                    }
                }
            }
        }

        if !all_tf1 {
            while r < hi {
                if ((l1[(r >> 3) as usize] >> (r & 7)) & 1) != 0 {
                    if nib >= nnib {
                        return false;
                    }
                    tf1 = false;
                    if nibble(nib_s, nib as usize) == 15 {
                        esc += 1;
                    }
                    nib += 1;
                }
                r += 1;
            }
        }
        r = hi;

        if let Some(gs_s) = gs {
            if tf1 != ((gs_s[g].flags & SIFT_GS_ALL_TF1) != 0) {
                return false;
            }
            if (gs_s[g].flags & SIFT_GS_TF_CKPT) != 0 {
                let cnt = hi - gstart;
                let cr = [cnt / 4, cnt / 2, (3 * cnt) / 4];
                if ck_i >= tf_ckpts.len() || tf_ckpts[ck_i].group_idx != g as u32 {
                    return false;
                }
                for (ci, &cr_v) in cr.iter().enumerate() {
                    let cn = l1_count(l1, gstart, cr_v);
                    let ce = escapes_from(nib_s, gnib, cn);
                    if get_u24(tf_ckpts[ck_i].nib_rel[ci]) != cn
                        || get_u24(tf_ckpts[ck_i].esc_rel[ci]) != ce
                    {
                        return false;
                    }
                }
                ck_i += 1;
            }
            if (gs_s[g].flags & SIFT_GS_BLKBOUND) != 0 {
                row_i += 1;
            }
        }
    }

    if let Some(gs_s) = gs {
        if fmt11 {
            if ck_i != tf_ckpts.len() {
                return false;
            }
            let mut rp = 0u32;
            for (w, wd) in windir.iter().enumerate() {
                let first = w * SIFT_POST_WINDOW;
                let last = (first + SIFT_POST_WINDOW).min(ng as usize);
                let mut mb = 0u8;
                let last_key = u32_at(blob, 12 + (last - 1) * 4);
                if wd.row_prefix != rp || get_u24(wd.last_gid) != (last_key >> 8) {
                    return false;
                }
                for g_ent in &gs_s[first..last] {
                    mb = mb.max(g_ent.bound);
                    rp += u32::from((g_ent.flags & SIFT_GS_BLKBOUND) != 0);
                }
                if wd.max_bound != mb {
                    return false;
                }
            }
        }
    } else if !list_restarts.is_empty() {
        let mut prev = CListRestart::default();
        for (ri, &rec) in list_restarts.iter().enumerate() {
            let rr = ((ri as u32) + 1) * (SIFT_LIST_RESTART_STEP as u32);
            let cn = if all_tf1 { 0 } else { l1_count(l1, 0, rr) };
            let ce = if all_tf1 {
                0
            } else {
                escapes_from(nib_s, 0, cn)
            };
            if rec.codec_off >= codec_len
                || (ri > 0 && rec.codec_off <= prev.codec_off)
                || (ri > 0 && rec.prev_key <= prev.prev_key)
                || rec.nib_base != cn
                || rec.esc_base != ce
            {
                return false;
            }
            prev = rec;
        }
    }

    !(!all_tf1
        && (nib != nnib
            || esc_base_off + (esc as usize) != blob.len()
            || ((df & 7) != 0 && (l1[(df >> 3) as usize] >> (df & 7)) != 0)
            || ((nnib & 1) != 0 && nibble(nib_s, nnib as usize) != 0)))
}

/// Fills uniform `CGroupBounds` entries either from explicit `gids` or a contiguous range `lo..lo+n`.
pub fn fill_uniform_bounds(out: &mut [CGroupBounds], gids: Option<&[u32]>, lo: u32, max_bound: u8) {
    for (i, slot) in out.iter_mut().enumerate() {
        slot.gid = match gids {
            Some(g) => g[i],
            None => lo + (i as u32),
        };
        slot.bound = max_bound;
        slot.blk_bound.fill(max_bound);
    }
}

/// Computes `sift_post_fmt11_bytes` (`posting.c`).
#[must_use]
pub const fn post_fmt11_bytes(flags: u8, nlist_restart: u32, nwin: u32, ntf_ckpts: u32) -> u64 {
    if (flags & SIFT_TERM_FMT11) == 0 {
        return 0;
    }
    if (flags & 0x01) != 0 {
        (nlist_restart as u64) * 24
    } else {
        8 + (nwin as u64) * 8 + (ntf_ckpts as u64) * 24
    }
}

/// Computes and validates `post_stream_finish` offsets (`posting.c`).
/// Returns `Some((bmw_off, nbmw, l1_off, nib_off, esc_off, poslen, nck))` or `None` if corrupt.
#[must_use]
pub fn stream_finish_layout(
    flags: u8,
    df: u32,
    nnib: u32,
    pos_len: u64,
    mut l1: u64,
    end: u64,
) -> Option<(u64, u32, u64, u64, u64, u64, u32)> {
    let mut bmw = 0u64;
    let mut nbmw = 0u32;
    if (flags & 0x20) != 0 {
        bmw = l1;
        nbmw = (u64::from(df).div_ceil(128)) as u32;
        l1 += u64::from(nbmw) * 4;
    }
    let nib = l1 + u64::from(df).div_ceil(8);
    let esc = nib + u64::from(nnib).div_ceil(2);
    if l1 > end || ((flags & SIFT_TERM_ALL_TF1) == 0 && esc > end) {
        return None;
    }
    let mut out_poslen = 0u64;
    let mut nck = 0u32;
    if (flags & 0x08) != 0 {
        let ckpt_sz: u64 = if (flags & 0x40) != 0 { 8 } else { 4 };
        out_poslen = pos_len;
        nck = u64::from(df).div_ceil(32) as u32;
        if u64::from(nck) * ckpt_sz > out_poslen {
            return None;
        }
    }
    Some((bmw, nbmw, l1, nib, esc, out_poslen, nck))
}

pub(crate) struct StreamTfAfterL1Args<'a0> {
    pub(crate) l1: &'a0 [u8],
    pub(crate) l1_bit_off: u32,
    pub(crate) skip_r: u32,
    pub(crate) blk_cnt: u32,
    pub(crate) start_nib: u32,
    pub(crate) ne: u32,
    pub(crate) start_esc: u32,
    pub(crate) ee: u64,
    pub(crate) exact_group: bool,
}
/// Evaluates `post_stream_tf_range` nibble slice after reading L1 (`tf.h`).
/// Returns `Some((skip_nib, blk_nn, nbytes, nib_read_off))` or `None` if corrupt.
#[must_use]
pub(crate) fn stream_tf_after_l1(
    StreamTfAfterL1Args {
        l1,
        l1_bit_off,
        skip_r,
        blk_cnt,
        start_nib,
        ne,
        start_esc,
        ee,
        exact_group,
    }: StreamTfAfterL1Args<'_>,
) -> Option<(u32, u32, usize, u64)> {
    let skip_nib = if skip_r > 0 {
        l1_count(l1, l1_bit_off, skip_r)
    } else {
        0
    };
    let blk_nn = l1_count(l1, l1_bit_off + skip_r, blk_cnt);
    if skip_nib > ne - start_nib || blk_nn > ne - start_nib - skip_nib {
        return None;
    }
    if exact_group && blk_nn != ne - start_nib {
        return None;
    }
    let (nbytes, nib_read_off) = if skip_nib > 0 && u64::from(start_esc) < ee {
        let nb = u64::from(start_nib + skip_nib + blk_nn).div_ceil(2) - u64::from(start_nib) / 2;
        (nb as usize, u64::from(start_nib) / 2)
    } else if blk_nn > 0 {
        let nb = u64::from(start_nib + skip_nib + blk_nn).div_ceil(2)
            - u64::from(start_nib + skip_nib) / 2;
        (nb as usize, u64::from(start_nib + skip_nib) / 2)
    } else {
        (0usize, u64::from(start_nib + skip_nib) / 2)
    };
    Some((skip_nib, blk_nn, nbytes, nib_read_off))
}

/// Evaluates `post_stream_tf_range` escape slice after reading nibbles (`tf.h`).
/// Returns `Some((skip_esc, blk_ne, nib_off))` or `None` if corrupt.
#[must_use]
pub(crate) fn stream_tf_after_nib(
    nib: &[u8],
    start_nib: u32,
    skip_nib: u32,
    blk_nn: u32,
    start_esc: u32,
    ee: u64,
    exact_group: bool,
) -> Option<(u32, u32, u32)> {
    let (skip_esc, blk_ne, nib_off) = if skip_nib > 0 && u64::from(start_esc) < ee {
        (
            escapes_from(nib, start_nib & 1, skip_nib),
            escapes_from(nib, (start_nib & 1) + skip_nib, blk_nn),
            (start_nib & 1) + skip_nib,
        )
    } else {
        let bne = if blk_nn > 0 && u64::from(start_esc) < ee {
            escapes_from(nib, (start_nib + skip_nib) & 1, blk_nn)
        } else {
            0
        };
        (0, bne, (start_nib + skip_nib) & 1)
    };
    if u64::from(skip_esc) > ee - u64::from(start_esc)
        || u64::from(blk_ne) > ee - u64::from(start_esc) - u64::from(skip_esc)
    {
        return None;
    }
    if exact_group && u64::from(blk_ne) != ee - u64::from(start_esc) {
        return None;
    }
    Some((skip_esc, blk_ne, nib_off))
}

const SIFT_INLINE_MAX: u32 = 2;
const SIFT_SPAN_MIN_DF: u32 = 1024;
const SIFT_GROUP_PAGES_U32: u32 = 256;
const SIFT_MAX_OFF_U32: u32 = 512;
const SIFT_MAX_W_USIZE: usize = 64;
const SIFT_GRP_BYTES_USIZE: usize = 256 * 64;
const SIFT_KERN_PAD_USIZE: usize = 64;

/// Computes posting blob byte length excluding trailing position bytes, or `None` if corrupt.
#[inline]
#[must_use]
pub const fn post_blob_len(flags: u8, post_len: u64, pos_len: u64) -> Option<u64> {
    let pos = if (flags & SIFT_TERM_POS) != 0 {
        pos_len
    } else {
        0
    };
    if pos > post_len {
        None
    } else {
        Some(post_len - pos)
    }
}

/// True when a posting list should stream on demand rather than loading the whole blob
/// (`post_stream_preferred` in `src/bm25/bridge/posting.c`).
#[inline]
#[must_use]
pub const fn post_stream_preferred(
    flags: u8,
    df: u32,
    blob_len: usize,
    blob_keep_min: usize,
    can_keep: bool,
) -> bool {
    let list_restarts = (df as usize) / SIFT_LIST_RESTART_STEP;
    let can_stream = (flags & SIFT_TERM_INLINE) == 0
        && ((flags & SIFT_TERM_SPARSE) == 0
            || ((flags & SIFT_TERM_FMT11) != 0 && list_restarts > 0));
    can_stream && blob_len >= blob_keep_min && !can_keep
}

/// Computes the SIMD-padded cursor scratch buffer size for one term (`cursor_buf`).
#[inline]
#[must_use]
pub fn post_cursor_buf_size(flags: u8, df: u32) -> usize {
    let full = SIFT_GRP_BYTES_USIZE + SIFT_KERN_PAD_USIZE;
    if (flags & (SIFT_TERM_INLINE | SIFT_TERM_SPARSE)) != 0 {
        let small =
            (df.min(SIFT_GROUP_PAGES_U32) as usize) * SIFT_MAX_W_USIZE + SIFT_KERN_PAD_USIZE;
        full.min(small)
    } else {
        full
    }
}

/// Validates inline posting keys in a dictionary entry (`post_attach` inline branch).
#[must_use]
pub fn post_validate_inline(flags: u8, df: u32, inline_keys: &[u64]) -> bool {
    if (flags & SIFT_TERM_INLINE) == 0 || df == 0 || df > SIFT_INLINE_MAX {
        return false;
    }
    let n = (df as usize).min(inline_keys.len());
    for &k in &inline_keys[..n] {
        let off = (k & 0xffff) as u32;
        if off == 0 || off > SIFT_MAX_OFF_U32 {
            return false;
        }
    }
    true
}

/// Counts groups with per-block bound rows (`sift_post_group_stats`).
#[must_use]
pub fn post_count_blkbound_rows(gs: &[CGroupScore]) -> u32 {
    let mut nrows = 0u32;
    for g in gs {
        if (g.flags & SIFT_GS_BLKBOUND) != 0 {
            nrows += 1;
        }
    }
    nrows
}

/// Computes BMW128 scan block range and BM25 scaling terms (`sift_post_bmw128_ub`).
#[must_use]
pub fn post_bmw128_ub_params(
    rank_lo: u32,
    rank_hi: u32,
    df: u32,
    nbmw: u32,
    k1: f32,
    b: f32,
    avgdl: f32,
) -> Option<(u32, u32, f32, f32)> {
    if nbmw == 0 || rank_lo >= rank_hi || rank_lo >= df {
        return None;
    }
    let hi = rank_hi.min(df);
    let blo = rank_lo >> 7;
    let bhi = ((hi - 1) >> 7).min(nbmw - 1);
    let k1_1mb = k1 * (1.0_f32 - b);
    let k1_b_inv = if avgdl > 0.0_f32 {
        (k1 * b) / avgdl
    } else {
        0.0_f32
    };
    Some((blo, bhi - blo + 1, k1_1mb, k1_b_inv))
}

/// Plans LIST-term uniform bounds allocation (`sift_post_bounds`).
/// Returns `(mode, count)` where `mode`: `-1` = corrupt (`hi < lo`), `1` = dense span `[lo..=hi]`,
/// `0` = decode distinct gids with scratch capacity `count`.
#[must_use]
pub fn post_bounds_span_plan(has_blob: bool, df: u32, lo: u32, hi: u32) -> (i32, usize) {
    let use_span = has_blob && df > SIFT_SPAN_MIN_DF;
    if use_span && hi < lo {
        return (-1, 0);
    }
    if use_span && df > hi - lo {
        return (1, (hi - lo + 1) as usize);
    }
    let cap = if use_span {
        (df as usize).min((hi - lo + 1) as usize)
    } else {
        (df as usize).max(1)
    };
    (0, cap)
}
