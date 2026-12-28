use super::blob::{sift_blob_check, sift_blob_kind, sift_rs_blob_n};
use super::{SIFT_GROUPED, SIFT_LIST, SIFT_LIST_BLOCK, SIFT_LIST_OB_MAX, SiftTermInfo, ld32};
use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_bm25::SIFT_BLKS_PER_SB;
use sift_bm25::posting::postw_logic::{
    CGroupScore as SiftGroupScore, CListRestart as SiftListRestart, CTfCkpt as SiftTfCkpt,
    CWinDirEnt as SiftWinDirEnt,
};
use sift_bm25::varint::align4;
pub(crate) const SIFT_POST_WINDOW: u64 = 8;
use crate::abi::SIFT_POS_EVERY;
const SIFT_BMW128_SIZE: u64 = 128;
pub(crate) const SIFT_LIST_RESTART_STEP: u64 = (SIFT_LIST_BLOCK as u64) * 8;
use crate::consts::{SIFT_TERM_ALL_TF1, SIFT_TERM_FMT11, SIFT_TERM_POS, SIFT_TERM_SPARSE};
const SIFT_TERM_BMW128: u8 = 0x20;
const SIFT_TERM_POS64: u8 = 0x40;
const SIFT_GS_BLKBOUND: u8 = 0x02;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
use sift_bm25::bitmap::grouped_table_bytes;
#[inline]
const fn list_restart_count(df: u64) -> u64 {
    if df > SIFT_LIST_RESTART_STEP {
        (df - 1) / SIFT_LIST_RESTART_STEP
    } else {
        0
    }
}
pub unsafe fn sift_rs_post_attach_parse(
    inf: &SiftTermInfo,
    blob: *const u8,
    bloblen: u64,
    verify: bool,
    out: *mut SiftPostSidecar,
    detail_out: &mut *const c_char,
) -> c_int {
    unsafe {
        *detail_out = ptr::null();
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
            let nck = u64::from(inf.df).div_ceil(SIFT_POS_EVERY as u64);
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
            if inf.codec_len < grouped_table_bytes(0, false) as u64 {
                return 1;
            }
            let ng0 = ld32(blob.add(8));
            if grouped_table_bytes(ng0, false) as u64 > inf.codec_len {
                return 1;
            }
        }
        let mut bn_err = ptr::null();
        let bn = sift_rs_blob_n(blob, &mut bn_err);
        if !bn_err.is_null() {
            *detail_out = bn_err;
            return 3;
        }
        if bn != inf.df || (sparse && u32::from(*blob.add(1)) > SIFT_LIST_OB_MAX) {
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
                let (mut nrows_hdr, mut ntf_ckpts, mut nrows_cnt) = (0u32, 0u32, 0u32);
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
                        blk_bytes += SIFT_BLKS_PER_SB as u64;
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
pub(crate) unsafe fn sift_rs_tf_list_seek(
    pos_io: &mut sift_bm25::posting::tf::CTfPos,
    r: u32,
    list_restarts: &[u8],
    nlist_restart: u32,
    l1: *const u8,
    nib: *const u8,
    nnib: u32,
) -> bool {
    let (pos, l1_s, nib_s, lr_raw) = unsafe {
        (
            &mut *pos_io,
            opt_slice(l1, (r as usize).div_ceil(8)),
            opt_slice(nib, (nnib as usize).div_ceil(2)),
            list_restarts,
        )
    };
    let restarts = decode_list_restarts(lr_raw, nlist_restart as usize);
    match sift_bm25::posting::tf::list_tf_seek(*pos, r, &restarts, l1_s, nib_s, nnib) {
        Ok(p) => {
            *pos = p;
            true
        }
        Err(_) => false,
    }
}
pub(crate) unsafe fn sift_rs_tf_check_bounds(
    l1: *const u8,
    nib: *const u8,
    nnib: u32,
    elen: u64,
    pos: sift_bm25::posting::tf::CTfPos,
    n: u32,
) -> c_int {
    let l1_bytes = ((pos.rank as usize) + (n as usize)).div_ceil(8);
    let (l1_s, nib_s) = unsafe {
        (
            opt_slice(l1, l1_bytes),
            opt_slice(nib, (nnib as usize).div_ceil(2)),
        )
    };
    sift_bm25::posting::tf::tf_check_bounds(l1_s, nib_s, nnib, elen, pos, n)
}
pub(crate) struct SiftRsTfGroupedBlockSeekArgs<'a0, 'a1> {
    pub(crate) base: u32,
    pub(crate) n: u32,
    pub(crate) blk_rank: u32,
    pub(crate) gs: *const SiftGroupScore,
    pub(crate) gidx: u32,
    pub(crate) tf_ckpts: &'a0 [SiftTfCkpt],
    pub(crate) l1: *const u8,
    pub(crate) nib: *const u8,
    pub(crate) nnib: u32,
    pub(crate) pos_out: &'a1 mut sift_bm25::posting::tf::CTfPos,
}
pub(crate) unsafe fn sift_rs_tf_grouped_block_seek(
    SiftRsTfGroupedBlockSeekArgs {
        base,
        n,
        blk_rank,
        gs,
        gidx,
        tf_ckpts,
        l1,
        nib,
        nnib,
        pos_out,
    }: SiftRsTfGroupedBlockSeekArgs<'_, '_>,
) -> bool {
    let l1_bytes = ((base as usize) + (blk_rank as usize)).div_ceil(8);
    let (gs_ref, cks, l1_s, nib_s) = unsafe {
        (
            &*gs,
            tf_ckpts,
            opt_slice(l1, l1_bytes),
            opt_slice(nib, (nnib as usize).div_ceil(2)),
        )
    };
    match sift_bm25::posting::tf::grouped_block_tf_seek(
        sift_bm25::posting::tf::GroupedBlockTfSeekArgs {
            base,
            n,
            blk_rank,
            gs: gs_ref,
            gidx,
            ckpts: cks,
            l1: l1_s,
            nib: nib_s,
            nnib,
        },
    ) {
        Ok(p) => {
            *pos_out = p;
            true
        }
        Err(_) => false,
    }
}
pub(crate) struct SiftRsListRestartSeekArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) list_restarts: &'a0 [u8],
    pub(crate) nlist_restart: u32,
    pub(crate) tkey: u64,
    pub(crate) cur_i: u32,
    pub(crate) codec_len: u64,
    pub(crate) codec_off_out: &'a1 mut u64,
    pub(crate) prev_key_out: &'a2 mut u64,
    pub(crate) rr_out: &'a3 mut u32,
}
pub(crate) fn sift_rs_list_restart_seek(
    SiftRsListRestartSeekArgs {
        list_restarts,
        nlist_restart,
        tkey,
        cur_i,
        codec_len,
        codec_off_out,
        prev_key_out,
        rr_out,
    }: SiftRsListRestartSeekArgs<'_, '_, '_, '_>,
) -> c_int {
    let raw = list_restarts;
    let restarts = decode_list_restarts(raw, nlist_restart as usize);
    match sift_bm25::posting::tf::list_restart_seek_plan(&restarts, tkey, cur_i, codec_len) {
        Ok(Some((off, prev, rr))) => {
            *codec_off_out = off;
            *prev_key_out = prev;
            *rr_out = rr;
            1
        }
        Ok(None) => 0,
        Err(rc) => rc,
    }
}
pub(crate) unsafe fn sift_rs_post_expand_bounds(
    bounds: *mut sift_bm25::posting::tf::CGroupBounds,
    keys: &[u32],
    score: *const SiftGroupScore,
    rows: *const u8,
    n: u32,
) {
    unsafe {
        let nu = n as usize;
        let (bs, ks, scs) = (opt_slice_mut(bounds, nu), keys, opt_slice(score, nu));
        let nrows = scs
            .iter()
            .filter(|s| (s.flags & SIFT_GS_BLKBOUND) != 0)
            .count();
        let rs = opt_slice(rows, nrows * SIFT_BLKS_PER_SB);
        sift_bm25::posting::tf::expand_bounds(ks, scs, rs, bs);
    }
}
pub(crate) struct SiftRsPostCheckMemArgs<'a0, 'a1, 'a2> {
    pub(crate) info: *const SiftTermInfo,
    pub(crate) blob: *const u8,
    pub(crate) bloblen: usize,
    pub(crate) ng: u32,
    pub(crate) gs: *const SiftGroupScore,
    pub(crate) blkrows: *const u8,
    pub(crate) tf_ckpts: &'a0 [SiftTfCkpt],
    pub(crate) windir: &'a1 [SiftWinDirEnt],
    pub(crate) list_restarts: &'a2 [u8],
    pub(crate) nlist_restart: u32,
    pub(crate) l1: *const u8,
    pub(crate) nib: *const u8,
    pub(crate) esc: *const u8,
}
pub(crate) unsafe fn sift_rs_post_check_mem(
    SiftRsPostCheckMemArgs {
        info,
        blob,
        bloblen,
        ng,
        gs,
        blkrows,
        tf_ckpts,
        windir,
        list_restarts,
        nlist_restart,
        l1,
        nib,
        esc,
    }: SiftRsPostCheckMemArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let inf = &*info;
        let blob_opt = if blob.is_null() {
            None
        } else {
            Some(opt_slice(blob, bloblen))
        };
        let gs_opt = if gs.is_null() {
            None
        } else {
            Some(opt_slice(gs, ng as usize))
        };
        let nrows = gs_opt.map_or(0, |s| {
            s.iter()
                .filter(|g| (g.flags & SIFT_GS_BLKBOUND) != 0)
                .count()
        });
        let (br, cks, wd, lr_raw) = (
            opt_slice(blkrows, nrows * SIFT_BLKS_PER_SB),
            tf_ckpts,
            windir,
            list_restarts,
        );
        let restarts = decode_list_restarts(lr_raw, nlist_restart as usize);
        let [l1_start, nib_start, esc_start] = [l1, nib, esc]
            .map(|p| (!p.is_null() && !blob.is_null()).then(|| p.addr().wrapping_sub(blob.addr())));
        sift_bm25::posting::tf::post_check_mem(sift_bm25::posting::tf::PostCheckMemArgs {
            df: inf.df,
            flags: inf.flags,
            nnib: inf.nnib,
            codec_len: inf.codec_len,
            inline_keys: &inf.inline_keys,
            inline_tf: &inf.inline_tf,
            blob: blob_opt,
            ng,
            gs: gs_opt,
            blkrows: br,
            tf_ckpts: cks,
            windir: wd,
            list_restarts: &restarts,
            l1_off: l1_start,
            nib_off: nib_start,
            esc_off: esc_start,
        })
    }
}
pub unsafe fn sift_rs_post_fill_uniform_bounds(
    bounds: &mut [sift_bm25::posting::tf::CGroupBounds],
    gids: *const u32,
    lo: u32,
    n: u32,
    max_bound: u8,
) {
    let nu = n as usize;
    let (bs, gs) = unsafe {
        (
            bounds,
            if gids.is_null() {
                None
            } else {
                Some(opt_slice(gids, nu))
            },
        )
    };
    sift_bm25::posting::tf::fill_uniform_bounds(bs, gs, lo, max_bound);
}
pub use sift_bm25::posting::tf::post_fmt11_bytes as sift_rs_post_fmt11_bytes;
