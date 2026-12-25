//! C-ABI FFI replacement for `src/bm25/posting/posting.c` sidecar parsing,
//! validation, stream header parsing, and bound/stats helpers.

use core::ffi::{c_char, c_int};
use core::ptr;
use sift_bm25::varint::align4;

use super::blob::{sift_blob_check, sift_blob_kind, sift_rs_blob_n};
use super::{SIFT_GROUPED, SIFT_LIST, SIFT_LIST_BLOCK, SIFT_LIST_OB_MAX, SiftTermInfo, ld32};
use sift_bm25::posting::postw_logic::{
    CGroupScore as SiftGroupScore, CListRestart as SiftListRestart, CTfCkpt as SiftTfCkpt,
    CWinDirEnt as SiftWinDirEnt,
};

const SIFT_BLKS_PER_SB: u64 = 16;
const SIFT_POST_WINDOW: u64 = 8;
const SIFT_POS_EVERY: u64 = 32;
const SIFT_BMW128_SIZE: u64 = 128;
const SIFT_LIST_RESTART_STEP: u64 = (SIFT_LIST_BLOCK as u64) * 8;

const SIFT_TERM_SPARSE: u8 = 0x01;
const SIFT_TERM_ALL_TF1: u8 = 0x04;
const SIFT_TERM_POS: u8 = 0x08;
const SIFT_TERM_BMW128: u8 = 0x20;
const SIFT_TERM_POS64: u8 = 0x40;
const SIFT_TERM_FMT11: u8 = 0x80;
const SIFT_GS_BLKBOUND: u8 = 0x02;

/// C-ABI mirror of `SiftScoreRef` in `src/bm25/posting/posting.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScoreRef {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub avgdl_ref: [f32; 14],
}

/// Parsed sidecar layout pointers for an in-memory posting blob (`post_attach`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPostSidecar {
    pub ng: u32,
    pub nwin: u32,
    pub ntf_ckpts: u32,
    pub nlist_restart: u32,
    pub nbmw: u32,
    pub nck: u32,
    pub windir: *const SiftWinDirEnt,
    pub gs: *const SiftGroupScore,
    pub blkrows: *const u8,
    pub tf_ckpts: *const SiftTfCkpt,
    pub list_restarts: *const u8,
    pub bmw: *const u8,
    pub l1: *const u8,
    pub nib: *const u8,
    pub esc: *const u8,
}

#[inline]
const fn grouped_table_bytes(ng: u64, poff64: bool) -> u64 {
    if poff64 {
        24 + 16 * ng
    } else {
        12 + 4 * (3 * ng + 2)
    }
}

#[inline]
const fn list_restart_count(df: u64) -> u64 {
    if df > SIFT_LIST_RESTART_STEP {
        (df - 1) / SIFT_LIST_RESTART_STEP
    } else {
        0
    }
}

/// Validates and parses an in-memory posting blob's header and sidecar layout.
/// Returns `0` on success, `1` for generic `corrupt_blob`, `2` for malformed blob with `*detail_out`.
///
/// # Safety
/// `info`, `blob[..bloblen + SIFT_KERN_PAD]`, `out`, and `detail_out` must be valid.
pub unsafe extern "C" fn sift_rs_post_attach_parse(
    info: *const SiftTermInfo,
    blob: *const u8,
    bloblen: u64,
    verify: bool,
    out: *mut SiftPostSidecar,
    detail_out: *mut *const c_char,
) -> c_int {
    // SAFETY: `info`, `out`, and `detail_out` are valid.
    unsafe {
        *detail_out = ptr::null();
        let inf = &*info;
        let mut sc = SiftPostSidecar {
            ng: 0,
            nwin: 0,
            ntf_ckpts: 0,
            nlist_restart: 0,
            nbmw: 0,
            nck: 0,
            windir: ptr::null(),
            gs: ptr::null(),
            blkrows: ptr::null(),
            tf_ckpts: ptr::null(),
            list_restarts: ptr::null(),
            bmw: ptr::null(),
            l1: ptr::null(),
            nib: ptr::null(),
            esc: ptr::null(),
        };

        if (inf.flags & SIFT_TERM_POS) != 0 {
            let ckpt_sz: u64 = if (inf.flags & SIFT_TERM_POS64) != 0 {
                8
            } else {
                4
            };
            let nck = u64::from(inf.df).div_ceil(SIFT_POS_EVERY);
            if nck * ckpt_sz > inf.pos_len {
                return 1;
            }
            sc.nck = nck as u32;
        }

        let sparse = (inf.flags & SIFT_TERM_SPARSE) != 0;
        let expect_kind = if sparse { SIFT_LIST } else { SIFT_GROUPED };
        if inf.codec_len > bloblen || inf.codec_len < 4 || sift_blob_kind(blob) != expect_kind {
            return 1;
        }
        if !sparse {
            if inf.codec_len < grouped_table_bytes(0, false) {
                return 1;
            }
            let ng0 = u64::from(ld32(blob.add(8)));
            if grouped_table_bytes(ng0, false) > inf.codec_len {
                return 1;
            }
        }
        let mut bn_err: *const c_char = ptr::null();
        let bn = sift_rs_blob_n(blob, &mut bn_err);
        if !bn_err.is_null() {
            *detail_out = bn_err;
            return 3;
        }
        if bn != inf.df {
            return 1;
        }
        if sparse && u32::from(*blob.add(1)) > SIFT_LIST_OB_MAX {
            return 1;
        }
        if verify {
            let det = sift_blob_check(blob, inf.codec_len as usize);
            if !det.is_null() {
                *detail_out = det;
                return 2;
            }
        }

        let l1_bytes = u64::from(inf.df).div_ceil(8);
        let nib_bytes = u64::from(inf.nnib).div_ceil(2);

        if bloblen > inf.codec_len {
            let mut p = blob.add(align4(inf.codec_len) as usize);
            let bend = blob.add(bloblen as usize);
            if p > bend {
                return 1;
            }
            if !sparse {
                let mut nrows_hdr = 0u32;
                let mut ntf_ckpts = 0u32;
                let mut nrows_cnt = 0u32;
                let mut blk_bytes = 0u64;
                sc.ng = ld32(blob.add(8));
                if (inf.flags & SIFT_TERM_FMT11) != 0 {
                    let nwin = u64::from(sc.ng).div_ceil(SIFT_POST_WINDOW);
                    let need = 8 + nwin * (core::mem::size_of::<SiftWinDirEnt>() as u64);
                    if (bend.offset_from(p) as u64) < need {
                        return 1;
                    }
                    nrows_hdr = ld32(p);
                    ntf_ckpts = ld32(p.add(4));
                    p = p.add(8);
                    if nrows_hdr > sc.ng || ntf_ckpts > sc.ng {
                        return 1;
                    }
                    sc.windir = p.cast::<SiftWinDirEnt>();
                    sc.nwin = nwin as u32;
                    p = p.add((nwin as usize) * core::mem::size_of::<SiftWinDirEnt>());
                }
                let gs_bytes = u64::from(sc.ng) * (core::mem::size_of::<SiftGroupScore>() as u64);
                if gs_bytes > (bend.offset_from(p) as u64) {
                    return 1;
                }
                sc.gs = p.cast::<SiftGroupScore>();
                sc.blkrows = p.add(gs_bytes as usize);
                for i in 0..sc.ng as usize {
                    if ((*sc.gs.add(i)).flags & SIFT_GS_BLKBOUND) != 0 {
                        nrows_cnt += 1;
                        blk_bytes += SIFT_BLKS_PER_SB;
                    }
                }
                if (inf.flags & SIFT_TERM_FMT11) != 0 && nrows_cnt != nrows_hdr {
                    return 1;
                }
                if blk_bytes > (bend.offset_from(sc.blkrows) as u64) {
                    return 1;
                }
                p = sc.blkrows.add(blk_bytes as usize);
                if ntf_ckpts > 0 {
                    let ck_bytes =
                        u64::from(ntf_ckpts) * (core::mem::size_of::<SiftTfCkpt>() as u64);
                    if ck_bytes > (bend.offset_from(p) as u64) {
                        return 1;
                    }
                    sc.tf_ckpts = p.cast::<SiftTfCkpt>();
                    sc.ntf_ckpts = ntf_ckpts;
                    p = p.add(ck_bytes as usize);
                }
            } else if (inf.flags & SIFT_TERM_FMT11) != 0 {
                let nlr = list_restart_count(u64::from(inf.df));
                if nlr > 0 {
                    let lr_bytes = nlr * (core::mem::size_of::<SiftListRestart>() as u64);
                    if lr_bytes > (bend.offset_from(p) as u64) {
                        return 1;
                    }
                    sc.list_restarts = p;
                    sc.nlist_restart = nlr as u32;
                    p = p.add(lr_bytes as usize);
                }
            }

            if (inf.flags & SIFT_TERM_BMW128) != 0 {
                let nbmw = u64::from(inf.df).div_ceil(SIFT_BMW128_SIZE);
                let bmw_bytes = nbmw * 4;
                if p > bend || bmw_bytes > (bend.offset_from(p) as u64) {
                    return 1;
                }
                sc.bmw = p;
                sc.nbmw = nbmw as u32;
                p = p.add(bmw_bytes as usize);
            }

            sc.l1 = p;
            sc.nib = p.add(l1_bytes as usize);
            sc.esc = sc.nib.add(nib_bytes as usize);
            if p > bend
                || ((inf.flags & SIFT_TERM_ALL_TF1) == 0
                    && (inf.nnib == 0 || (bend.offset_from(p) as u64) < l1_bytes + nib_bytes))
            {
                return 1;
            }
        } else if !sparse
            || (inf.flags & SIFT_TERM_ALL_TF1) == 0
            || (inf.flags & SIFT_TERM_BMW128) != 0
            || ((inf.flags & SIFT_TERM_FMT11) != 0 && list_restart_count(u64::from(inf.df)) > 0)
        {
            return 1;
        }

        *out = sc;
        0
    }
}

fn decode_list_restarts(raw: &[u8], count: usize) -> Vec<SiftListRestart> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = &raw[i * 24..(i + 1) * 24];
        let mut u64_a = [0u8; 8];
        let mut u64_b = [0u8; 8];
        let mut u32_a = [0u8; 4];
        let mut u32_b = [0u8; 4];
        u64_a.copy_from_slice(&b[0..8]);
        u64_b.copy_from_slice(&b[8..16]);
        u32_a.copy_from_slice(&b[16..20]);
        u32_b.copy_from_slice(&b[20..24]);
        out.push(SiftListRestart {
            codec_off: u64::from_le_bytes(u64_a),
            prev_key: u64::from_le_bytes(u64_b),
            nib_base: u32::from_le_bytes(u32_a),
            esc_base: u32::from_le_bytes(u32_b),
        });
    }
    out
}

/// Seeks resident LIST TF stream to rank `r` (`tf.h:list_tf_seek`).
/// Returns `true` on success, `false` if L1 nibbles exceed `nnib`.
///
/// # Safety
/// `l1`, `nib`, optional `list_restarts[..nlist_restart*24]`, and `pos_io` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tf_list_seek(
    pos_io: *mut sift_bm25::posting::tf_ops::CTfPos,
    r: u32,
    list_restarts: *const u8,
    nlist_restart: u32,
    l1: *const u8,
    nib: *const u8,
    nnib: u32,
) -> bool {
    // SAFETY: caller guarantees valid slices covering `r` bits / `nnib` nibbles.
    let (pos, l1_s, nib_s, lr_raw) = unsafe {
        (
            &mut *pos_io,
            crate::guard::opt_slice(l1, (r as usize).div_ceil(8)),
            crate::guard::opt_slice(nib, (nnib as usize).div_ceil(2)),
            crate::guard::opt_slice(list_restarts, (nlist_restart as usize) * 24),
        )
    };
    let restarts = decode_list_restarts(lr_raw, nlist_restart as usize);
    match sift_bm25::posting::tf_ops::list_tf_seek(*pos, r, &restarts, l1_s, nib_s, nnib) {
        Ok(p) => {
            *pos = p;
            true
        }
        Err(_) => false,
    }
}

/// Validates TF stream bounds for `n` postings from `pos` (`tf.h:tf_check`).
///
/// # Safety
/// `l1` and `nib` must cover `pos.rank + n` bits and `nnib` nibbles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tf_check_bounds(
    l1: *const u8,
    nib: *const u8,
    nnib: u32,
    elen: u64,
    pos: sift_bm25::posting::tf_ops::CTfPos,
    n: u32,
) -> c_int {
    let l1_bytes = ((pos.rank as usize) + (n as usize)).div_ceil(8);
    // SAFETY: caller guarantees readable `l1` and `nib`.
    let (l1_s, nib_s) = unsafe {
        (
            crate::guard::opt_slice(l1, l1_bytes),
            crate::guard::opt_slice(nib, (nnib as usize).div_ceil(2)),
        )
    };
    sift_bm25::posting::tf_ops::tf_check_bounds(l1_s, nib_s, nnib, elen, pos, n)
}

/// Seeks resident GROUPED TF stream to `(base + blk_rank)` (`tf.h:sift_post_block_tf`).
///
/// # Safety
/// All pointers must be valid for their stated lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tf_grouped_block_seek(
    base: u32,
    n: u32,
    blk_rank: u32,
    gs: *const SiftGroupScore,
    gidx: u32,
    tf_ckpts: *const SiftTfCkpt,
    ntf_ckpts: u32,
    l1: *const u8,
    nib: *const u8,
    nnib: u32,
    pos_out: *mut sift_bm25::posting::tf_ops::CTfPos,
) -> bool {
    let l1_bytes = ((base as usize) + (blk_rank as usize)).div_ceil(8);
    // SAFETY: caller guarantees valid slices and pointers.
    let (gs_ref, cks, l1_s, nib_s) = unsafe {
        (
            &*gs,
            crate::guard::opt_slice(tf_ckpts, ntf_ckpts as usize),
            crate::guard::opt_slice(l1, l1_bytes),
            crate::guard::opt_slice(nib, (nnib as usize).div_ceil(2)),
        )
    };
    match sift_bm25::posting::tf_ops::grouped_block_tf_seek(
        base, n, blk_rank, gs_ref, gidx, cks, l1_s, nib_s, nnib,
    ) {
        Ok(p) => {
            // SAFETY: `pos_out` is writable.
            unsafe { *pos_out = p };
            true
        }
        Err(_) => false,
    }
}

/// Binary searches resident `list_restarts` (`tf.h:list_restart_seek`).
/// Returns `0` = no jump, `1` = jump applied, `-1` = corrupt `codec_off`.
///
/// # Safety
/// `list_restarts[..nlist_restart*24]` and output pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_list_restart_seek(
    list_restarts: *const u8,
    nlist_restart: u32,
    tkey: u64,
    cur_i: u32,
    codec_len: u64,
    codec_off_out: *mut u64,
    prev_key_out: *mut u64,
    rr_out: *mut u32,
) -> c_int {
    // SAFETY: `list_restarts` covers `nlist_restart * 24` readable bytes.
    let raw = unsafe { crate::guard::opt_slice(list_restarts, (nlist_restart as usize) * 24) };
    let restarts = decode_list_restarts(raw, nlist_restart as usize);
    match sift_bm25::posting::tf_ops::list_restart_seek_plan(&restarts, tkey, cur_i, codec_len) {
        Ok(Some((off, prev, rr))) => {
            // SAFETY: output pointers are writable.
            unsafe {
                *codec_off_out = off;
                *prev_key_out = prev;
                *rr_out = rr;
            }
            1
        }
        Ok(None) => 0,
        Err(rc) => rc,
    }
}

/// Expands `SiftGroupScore` + `rows` into `SiftGroupBounds[..n]` (`window.h:expand_bounds`).
///
/// # Safety
/// `bounds[..n]`, `keys[..n]`, `score[..n]`, and `rows` (16 bytes per `BLKBOUND` group) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_post_expand_bounds(
    bounds: *mut sift_bm25::posting::tf_ops::CGroupBounds,
    keys: *const u32,
    score: *const SiftGroupScore,
    rows: *const u8,
    n: u32,
) {
    let nu = n as usize;
    // SAFETY: caller guarantees valid slices of length `nu`.
    let (bs, ks, scs) = unsafe {
        (
            crate::guard::opt_slice_mut(bounds, nu),
            crate::guard::opt_slice(keys, nu),
            crate::guard::opt_slice(score, nu),
        )
    };
    let nrows = scs
        .iter()
        .filter(|s| (s.flags & SIFT_GS_BLKBOUND) != 0)
        .count();
    // SAFETY: `rows` covers `nrows * 16` readable bytes.
    let rs = unsafe { crate::guard::opt_slice(rows, nrows * 16) };
    sift_bm25::posting::tf_ops::expand_bounds(ks, scs, rs, bs);
}

/// Exhaustively validates an in-memory posting cursor (`tf.h:sift_post_check`).
///
/// # Safety
/// All non-null pointers must lie within `blob[..bloblen]` or match `info`/`ng`/`nwin`/`ntf_ckpts`/`nlist_restart`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_post_check_mem(
    info: *const SiftTermInfo,
    blob: *const u8,
    bloblen: usize,
    ng: u32,
    gs: *const SiftGroupScore,
    blkrows: *const u8,
    tf_ckpts: *const SiftTfCkpt,
    ntf_ckpts: u32,
    windir: *const SiftWinDirEnt,
    nwin: u32,
    list_restarts: *const u8,
    nlist_restart: u32,
    l1: *const u8,
    nib: *const u8,
    esc: *const u8,
) -> bool {
    // SAFETY: caller guarantees `info` and valid slices inside `blob[..bloblen]`.
    let inf = unsafe { &*info };
    let blob_opt = if blob.is_null() {
        None
    } else {
        // SAFETY: `blob[..bloblen]` is readable.
        Some(unsafe { crate::guard::opt_slice(blob, bloblen) })
    };
    let gs_opt = if gs.is_null() {
        None
    } else {
        // SAFETY: `gs[..ng]` is readable.
        Some(unsafe { crate::guard::opt_slice(gs, ng as usize) })
    };
    let nrows = gs_opt.map_or(0, |s| {
        s.iter()
            .filter(|g| (g.flags & SIFT_GS_BLKBOUND) != 0)
            .count()
    });
    // SAFETY: sidecar slices are readable for their verified lengths.
    let (br, cks, wd, lr_raw) = unsafe {
        (
            crate::guard::opt_slice(blkrows, nrows * 16),
            crate::guard::opt_slice(tf_ckpts, ntf_ckpts as usize),
            crate::guard::opt_slice(windir, nwin as usize),
            crate::guard::opt_slice(list_restarts, (nlist_restart as usize) * 24),
        )
    };
    let restarts = decode_list_restarts(lr_raw, nlist_restart as usize);
    let ptr_off = |p: *const u8| -> Option<usize> {
        if p.is_null() || blob.is_null() {
            None
        } else {
            // SAFETY: `p` points inside `blob[..=bloblen]`.
            Some(unsafe { p.offset_from(blob) } as usize)
        }
    };
    sift_bm25::posting::tf_ops::post_check_mem(
        inf.df,
        inf.flags,
        inf.nnib,
        inf.codec_len,
        &inf.inline_keys,
        &inf.inline_tf,
        blob_opt,
        ng,
        gs_opt,
        br,
        cks,
        wd,
        &restarts,
        ptr_off(l1),
        ptr_off(nib),
        ptr_off(esc),
    )
}

/// # Safety
/// `bounds[..n]` writable; optional `gids[..n]` readable when non-null.
pub unsafe extern "C" fn sift_rs_post_fill_uniform_bounds(
    bounds: *mut sift_bm25::posting::tf_ops::CGroupBounds,
    gids: *const u32,
    lo: u32,
    n: u32,
    max_bound: u8,
) {
    let nu = n as usize;
    // SAFETY: `bounds[..nu]` is writable; `gids[..nu]` readable when non-null.
    let (bs, gs) = unsafe {
        (
            crate::guard::opt_slice_mut(bounds, nu),
            if gids.is_null() {
                None
            } else {
                Some(crate::guard::opt_slice(gids, nu))
            },
        )
    };
    sift_bm25::posting::tf_ops::fill_uniform_bounds(bs, gs, lo, max_bound);
}

pub extern "C" fn sift_rs_post_fmt11_bytes(
    flags: u8,
    nlist_restart: u32,
    nwin: u32,
    ntf_ckpts: u32,
) -> u64 {
    sift_bm25::posting::tf_ops::post_fmt11_bytes(flags, nlist_restart, nwin, ntf_ckpts)
}
