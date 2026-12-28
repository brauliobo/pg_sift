use super::SiftTermInfo;
use crate::guard::opt_slice;
use core::ffi::c_int;
use sift_bm25::walk_verify::{
    CDfClassStats, CLive2BoundEntry, CPartStats, WalkAccountTermArgs, account_df_class, df_class,
    doc_rank, sb_dirty_blocks, verify_live2_bounds, verify_live2_page, walk_account_term,
    walk_check_dl_row, walk_check_tids, walk_term_prefix,
};
pub type SiftLive2BoundEntry = CLive2BoundEntry;
pub type SiftPartStats = CPartStats;
pub type SiftDfClassStats = CDfClassStats;
pub unsafe fn sift_rs_doc_rank(
    rank_base: u64,
    before_page: u32,
    om: *const u64,
    off: c_int,
) -> u64 {
    let om_ref = unsafe { &*(om.cast::<[u64; 8]>()) };
    doc_rank(rank_base, before_page, om_ref, off as usize)
}
pub fn sift_rs_df_class(df: u32) -> c_int {
    df_class(df)
}
#[derive(Debug)]
pub struct SiftRsWalkAccountTermArgs<'a0, 'a1> {
    pub ps: &'a0 mut SiftPartStats,
    pub packed: bool,
    pub fmt64: bool,
    pub shared: c_int,
    pub len: c_int,
    pub info: &'a1 SiftTermInfo,
    pub ng: u32,
    pub nrows: u32,
    pub fmt11_bytes: u64,
}
pub fn sift_rs_walk_account_term(
    SiftRsWalkAccountTermArgs {
        ps,
        packed,
        fmt64,
        shared,
        len,
        info,
        ng,
        nrows,
        fmt11_bytes,
    }: SiftRsWalkAccountTermArgs<'_, '_>,
) {
    let (ps_ref, inf) = (&mut *ps, info);
    walk_account_term(WalkAccountTermArgs {
        ps: ps_ref,
        packed,
        fmt64,
        shared: shared as usize,
        len: len as usize,
        flags: inf.flags,
        df: inf.df,
        nnib: inf.nnib,
        post_len: inf.post_len,
        codec_len: inf.codec_len,
        pos_len: inf.pos_len,
        inline_k0: inf.inline_keys[0],
        inline_k1: inf.inline_keys[1],
        ng,
        nrows,
        fmt11_bytes,
    });
}
pub fn sift_rs_walk_account_df_class(cls: &mut SiftDfClassStats, n: u32, info: &SiftTermInfo) {
    let (c_ref, inf) = (&mut *cls, info);
    account_df_class(
        c_ref,
        n,
        inf.flags,
        inf.codec_len,
        inf.post_len,
        inf.pos_len,
    );
}
pub fn sift_rs_verify_live2_bounds(
    entries: &[SiftLive2BoundEntry],

    sb_lo: u32,
    sb_hi: u32,
    out_reason: &mut c_int,
) -> i64 {
    let es = entries;
    let (bad, reason) = verify_live2_bounds(es, sb_lo, sb_hi);
    if bad >= 0 {
        *out_reason = reason;
    }
    bad
}
pub unsafe fn sift_rs_walk_check_dl_row(
    om: *const u64,
    row: &[u16],

    verify: bool,
    ndocs_io: *mut u64,
    sum_io: &mut u64,
    bad_off_out: &mut c_int,
    bad_dl_out: &mut u16,
) -> bool {
    unsafe {
        let (om_ref, rs, nd, sm) = (&*(om.cast::<[u64; 8]>()), row, &mut *ndocs_io, &mut *sum_io);
        match walk_check_dl_row(om_ref, rs, verify, nd, sm) {
            Ok(()) => true,
            Err((o, dl)) => {
                *bad_off_out = o as i32;
                *bad_dl_out = dl;
                false
            }
        }
    }
}
pub unsafe fn sift_rs_verify_live2_page(
    om: *const u64,
    live_bytes: &[u8],

    dl: &[u16],
    sbdead_io: &mut u64,
    dead_dl_io: &mut u64,
    bad_wd_out: &mut c_int,
) -> bool {
    unsafe {
        let (om_ref, lb, dls, sd, ddl) = (
            &*(om.cast::<[u64; 8]>()),
            live_bytes,
            dl,
            &mut *sbdead_io,
            &mut *dead_dl_io,
        );
        match verify_live2_page(om_ref, lb, dls, sd, ddl) {
            Ok(()) => true,
            Err(wd) => {
                *bad_wd_out = wd as i32;
                false
            }
        }
    }
}
pub unsafe fn sift_rs_sb_dirty_blocks(
    has_row: *const bool,
    maskidx: *const u8,
    om_all: &[u64],

    rows_off: &[u8],

    rows_w: usize,
) -> u32 {
    let (hr, mi, om, ro) = unsafe {
        (
            &*(has_row.cast::<[bool; 256]>()),
            &*(maskidx.cast::<[u8; 256]>()),
            om_all,
            rows_off,
        )
    };
    sb_dirty_blocks(hr, mi, om, ro, rows_w)
}
pub unsafe fn sift_rs_walk_term_prefix(
    prev: *const u8,
    prevlen: c_int,
    term: &[u8],

    verify: bool,
    block_start: bool,
    shared_out: &mut c_int,
) -> bool {
    unsafe {
        let (p_opt, t_slice) = (
            if prevlen >= 0 {
                Some(opt_slice(prev, prevlen as usize))
            } else {
                None
            },
            term,
        );
        match walk_term_prefix(p_opt, t_slice, verify, block_start) {
            Some(sh) => {
                *shared_out = sh as i32;
                true
            }
            None => false,
        }
    }
}
pub fn sift_rs_walk_check_tids(
    tids: &[u64],

    gid: u32,
    n_before: u32,
    prev: u64,
    bad_idx_out: &mut u32,
) -> c_int {
    let ts = tids;
    match walk_check_tids(ts, gid, n_before, prev) {
        Ok(()) => 0,
        Err((idx, reason)) => {
            *bad_idx_out = idx as u32;
            reason
        }
    }
}
