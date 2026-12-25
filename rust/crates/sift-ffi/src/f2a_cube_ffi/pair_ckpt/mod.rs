//! Live Rust replacement for `src/col/f2/cube/pair_ckpt.c`.
//!
//! Compact `PairCheckpointV2` (`SEC_SCOPE_PAIR_CKPT_V2`, 0x041F), O(1)-RAM
//! streaming pair iterators (`Pck2Iter`, `SpmIter`, `RouteIter`), streaming
//! merge-diff, and lazy 1-block-cached `SiftScopePairMap` view.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashSet;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_ENT_ROUTE_MULTI, SIFT_PAIR_CKPT_V2_BLOCK, SIFT_PAIR_CKPT_V2_MAGIC,
    SIFT_PAIR_CKPT_V2_VER, SIFT_PCK2_BLK_HAS_MULT, SIFT_PCK2_BLK_SINGLETON, SIFT_PCK2_EXACT,
    SIFT_PCK2_MULT, SiftPairBlockV2C, SiftPairCkptV2HdrC, SiftPairIterC, SiftPairRunC,
    SiftPck2StageC, SiftRouteViewC, SiftScopeMemberSpanC, SiftScopeMetaC, SiftScopePairMapC,
    SiftScopeSectionC, StringInfoDataC, sift_f2a_bytes_read, sift_f2a_mcxt_switch,
    sift_f2a_pair_diff_cb, sift_f2a_pair_iter_close, sift_f2a_pair_iter_next,
    sift_f2a_pck2_init_probe, sift_f2a_pck2_make_ent_route_iter, sift_f2a_pck2_make_iter,
    sift_f2a_pck2_make_spm_iter, sift_f2a_pck2_probe_write, sift_f2a_phase_visit_pck2,
    sift_f2a_scope_stream_range, sift_f2a_scope_write, sift_f2a_scope_write_pad,
    sift_f2a_scpool_append, sift_f2a_scpool_close, sift_f2a_scpool_init, sift_f2a_scpool_len,
    sift_f2a_scpool_section,
};
use crate::f2a_cube_ffi::pairmap::{
    spm_key_of_res, spm_member_at_res, spm_member_lower_bound_res, spm_ordinal_at_res,
};
use crate::f2a_cube_ffi::route::ent_route_view_open_inner;
use crate::f2a_cube_ffi::wire::{WireCurC, put_var, si_append, wire_unzig, wire_zig};
use crate::f2a_cube_ffi::{palloc, pfree, repalloc_or_alloc, set_err, set_err_hint};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(super) unsafe fn pck2_iter_next_opt(
    it: *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> Result<Option<SiftPairRunC>, SiftStatus> {
    // SAFETY: `sift_f2a_pair_iter_next` initializes `run` when `*more` is true.
    unsafe {
        crate::f2a_cube_ffi::read_init_opt(|run, more| {
            // SAFETY: advances pair iterator via `SIFT_HOST_TRY`.
            sift_f2a_pair_iter_next(it, run, more, err)
        })
    }
}

/// Records phase visit, clears `*out`, and reads the v2 header (returning `Ok(None)` if absent).
///
/// # Safety
/// `s`, `out`, and `err` must be valid.
pub(super) unsafe fn pck2_begin_open<T>(
    s: *const SiftScopeSectionC,
    phase: u32,
    out: *mut *mut T,
    err: *mut SiftErrBuf,
) -> Result<Option<SiftPairCkptV2HdrC>, SiftStatus> {
    // SAFETY: records phase visit and initializes `*out`.
    unsafe {
        sift_f2a_phase_visit_pck2(phase);
        *out = ptr::null_mut();
    }
    // SAFETY: reads v2 checkpoint header.
    unsafe { pck2_read_hdr_opt(s, err) }
}

/// Reads a v2 pair-checkpoint header, returning `Ok(None)` if invalid/absent.
///
/// # Safety
/// `s` and `err` must be valid.
pub(super) unsafe fn pck2_read_hdr_opt(
    s: *const SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> Result<Option<SiftPairCkptV2HdrC>, SiftStatus> {
    // SAFETY: `sift_rs_f2a_pck2_read_hdr` initializes `out` when `*ok` is true.
    unsafe {
        crate::f2a_cube_ffi::read_init_opt(|out, ok| {
            // SAFETY: reads v2 checkpoint header.
            sift_rs_f2a_pck2_read_hdr(s, out, ok, err)
        })
    }
}

/// Flushes `stage` into `pool` without an overlay sink.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pck2_stage_flush_pool(
    stage: *mut SiftPck2StageC,
    pool: *mut c_void,
    blocks: *mut *mut SiftPairBlockV2C,
    nblocks: *mut u64,
    bcap: *mut u64,
    any_mult: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes staged block into `pool`.
    unsafe {
        sift_rs_f2a_pck2_stage_flush(
            stage,
            pool,
            ptr::null_mut(),
            blocks,
            nblocks,
            bcap,
            any_mult,
            err,
        )
    }
}

/// Finds the block index containing `member`, or `Ok(None)` if not present.
///
/// # Safety
/// `s`, `h`, and `err` must be valid.
pub(crate) unsafe fn pck2_find_block_opt(
    s: *const SiftScopeSectionC,
    h: &SiftPairCkptV2HdrC,
    member: i64,
    err: *mut SiftErrBuf,
) -> Result<Option<u64>, SiftStatus> {
    if h.nblocks == 0 {
        return Ok(None);
    }
    let mut bidx = 0u64;
    let mut found = false;
    // SAFETY: locates block for `member`.
    let st = unsafe {
        sift_rs_f2a_pck2_find_block(s, h, member, &mut bidx, ptr::null_mut(), &mut found, err)
    };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(found.then_some(bidx))
}

/// Decodes the `j`-th key delta and optional multiplicity from a v2 pair-checkpoint cursor.
#[inline]
pub(crate) fn pck2_decode_key_mult(
    cur: &mut WireCurC,
    j: u64,
    has_mult: bool,
    key: &mut i64,
) -> u64 {
    *key = if j == 0 {
        wire_unzig(cur.get_var())
    } else {
        (*key as u64).wrapping_add(cur.get_var()) as i64
    };
    if has_mult { cur.get_var() + 1 } else { 1 }
}

/// Writes assembled v2 checkpoint when `status.is_ok()`, then frees staging buffers and closes `pool`.
///
/// # Safety
/// All pointers must be valid for cleanup (and `out` valid when `status.is_ok()`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pck2_finish_and_cleanup(
    mut status: SiftStatus,
    out: *mut c_void,
    total_members: u64,
    total_pairs: u64,
    any_mult: bool,
    blocks: *mut SiftPairBlockV2C,
    nblocks: u64,
    stage_keys: *mut i64,
    stage_mults: *mut u64,
    pool: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if status.is_ok() {
        // SAFETY: writes assembled checkpoint section.
        status = unsafe {
            sift_rs_f2a_pck2_write_assembled(
                out,
                total_members,
                total_pairs,
                any_mult,
                blocks,
                nblocks,
                pool,
                err,
            )
        };
    }
    // SAFETY: frees temporary buffers and closes pool.
    unsafe {
        pfree(blocks.cast::<c_void>());
        pfree(stage_keys.cast::<c_void>());
        pfree(stage_mults.cast::<c_void>());
    }
    let mut eb_c = SiftErrBuf::zeroed();
    // SAFETY: closes pool.
    let _ = unsafe { sift_f2a_scpool_close(pool, false, &mut eb_c) };
    status
}

pub(crate) mod iter;
pub(crate) mod view;

pub use iter::{
    sift_rs_f2a_pck2_iter_close, sift_rs_f2a_pck2_iter_next, sift_rs_f2a_pck2_iter_open,
    sift_rs_f2a_pck2_iter_open_from, sift_rs_f2a_pck2_lookup, sift_rs_f2a_spm_iter_close,
    sift_rs_f2a_spm_iter_next, sift_rs_f2a_spm_iter_open, sift_rs_f2a_spm_iter_open_from,
};
pub use view::{
    sift_rs_f2a_ent_route_iter_open, sift_rs_f2a_pair_iter_diff, sift_rs_f2a_pck2_pairmap,
    sift_rs_f2a_pck2_probe_close, sift_rs_f2a_pck2_probe_key_at,
    sift_rs_f2a_pck2_probe_lower_bound, sift_rs_f2a_pck2_probe_member_at,
    sift_rs_f2a_pck2_probe_ordinal_at, sift_rs_f2a_route_iter_close, sift_rs_f2a_route_iter_next,
    sift_rs_f2a_scope_member_iter_open,
};

const PCK2_STAGE_RUNS: u32 = 4096;
const SIFT_SCOPE_POOL_INLINE: u64 = 16 * 1024 * 1024;

/// FFI entrypoint for `sift_pck2_read_hdr`.
///
/// # Safety
/// `s`, `h`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_read_hdr(
    s: *const SiftScopeSectionC,
    h: *mut SiftPairCkptV2HdrC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s`, `h`, `ok_out` are valid.
    let (sr, hr) = unsafe {
        *ok_out = false;
        (&*s, &mut *h)
    };
    let hsz = size_of::<SiftPairCkptV2HdrC>() as u64;
    if sr.len < hsz {
        return SiftStatus::Ok;
    }
    // SAFETY: reads header bytes.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(s.cast::<c_void>(), 0, hsz, h.cast::<c_void>(), err)
    });
    if hr.magic != SIFT_PAIR_CKPT_V2_MAGIC
        || hr.version != SIFT_PAIR_CKPT_V2_VER
        || (hr.flags & !(SIFT_PCK2_EXACT | SIFT_PCK2_MULT)) != 0
        || hr.blocks_off != hsz
        || hr.blocks_off > sr.len
    {
        return SiftStatus::Ok;
    }
    let bsz = size_of::<SiftPairBlockV2C>() as u64;
    let max_blocks = (sr.len - hr.blocks_off) / bsz;
    if hr.nblocks > max_blocks {
        return SiftStatus::Ok;
    }
    if hr.data_off != hr.blocks_off + hr.nblocks * bsz || hr.data_off > sr.len {
        return SiftStatus::Ok;
    }
    let ok = if hr.nmembers == 0 {
        hr.nblocks == 0 && hr.npairs == 0
    } else {
        hr.nblocks > 0
    };
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn pck2_read_block(
    s: *const SiftScopeSectionC,
    h: &SiftPairCkptV2HdrC,
    idx: u64,
    blk: &mut SiftPairBlockV2C,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bsz = size_of::<SiftPairBlockV2C>() as u64;
    // SAFETY: reads block descriptor `idx`.
    unsafe {
        sift_f2a_bytes_read(
            s.cast::<c_void>(),
            h.blocks_off + idx * bsz,
            bsz,
            ptr::from_mut(blk).cast::<c_void>(),
            err,
        )
    }
}

/// FFI entrypoint for `sift_pck2_check`.
///
/// # Safety
/// `s` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_check(
    s: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, initializes `*ok_out`, borrows `s`.
    let sr = unsafe {
        sift_f2a_phase_visit_pck2(0);
        *ok_out = false;
        &*s
    };
    let mut h = SiftPairCkptV2HdrC::default();
    let mut hok = false;
    // SAFETY: reads header.
    let st = unsafe { sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut hok, err) };
    if !st.is_ok() || !hok {
        return st;
    }
    let data_cap = sr.len - h.data_off;
    let mut sum_mem = 0u64;
    let mut prev_first = 0i64;
    for i in 0..h.nblocks {
        let mut blk = SiftPairBlockV2C::default();
        // SAFETY: reads block `i`.
        crate::try_status!(unsafe { pck2_read_block(s, &h, i, &mut blk, err) });
        if blk.nmembers == 0
            || u32::from(blk.nmembers) > SIFT_PAIR_CKPT_V2_BLOCK
            || (blk.flags & !(SIFT_PCK2_BLK_SINGLETON | SIFT_PCK2_BLK_HAS_MULT)) != 0
            || blk.data_off > data_cap
            || u64::from(blk.data_len) > data_cap - blk.data_off
        {
            return SiftStatus::Ok;
        }
        if i > 0 && blk.first_member <= prev_first {
            return SiftStatus::Ok;
        }
        prev_first = blk.first_member;
        sum_mem += u64::from(blk.nmembers);
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = sum_mem == h.nmembers };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pck2_exact`.
///
/// # Safety
/// `s` and `exact_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_exact(
    s: *const SiftScopeSectionC,
    exact_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut h = SiftPairCkptV2HdrC::default();
    let mut ok = false;
    // SAFETY: reads header.
    crate::try_status!(unsafe { sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut ok, err) });
    // SAFETY: `exact_out` is valid.
    unsafe { *exact_out = ok && (h.flags & SIFT_PCK2_EXACT) != 0 };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pck2_stage_flush`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pck2_stage_flush(
    st: *mut SiftPck2StageC,
    pool: *mut c_void,
    buf: *mut StringInfoDataC,
    blocks: *mut *mut SiftPairBlockV2C,
    nblocks: *mut u64,
    bcap: *mut u64,
    any_mult: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `st`.
    let str_m = unsafe {
        sift_f2a_phase_visit_pck2(1);
        &mut *st
    };
    if str_m.nmembers == 0 {
        return SiftStatus::Ok;
    }
    let mut bflags = 0u16;
    if str_m.all_single {
        bflags |= SIFT_PCK2_BLK_SINGLETON;
    }
    if str_m.has_mult {
        bflags |= SIFT_PCK2_BLK_HAS_MULT;
        // SAFETY: `any_mult` is valid.
        unsafe { *any_mult = true };
    }
    let mut encoded = Vec::with_capacity(1024);
    for i in 0..(str_m.nmembers as usize) {
        let r0 = str_m.run_off[i] as usize;
        let r1 = str_m.run_off[i + 1] as usize;
        let nd = r1 - r0;
        if i > 0 {
            put_var(
                &mut encoded,
                (str_m.members[i] as u64).wrapping_sub(str_m.members[i - 1] as u64),
            );
        }
        if (bflags & SIFT_PCK2_BLK_SINGLETON) == 0 {
            put_var(&mut encoded, nd as u64);
        }
        for j in 0..nd {
            // SAFETY: `r0 + j < str_m.nruns`.
            let k = unsafe { *str_m.keys.add(r0 + j) };
            if j == 0 {
                put_var(&mut encoded, wire_zig(k));
            } else {
                // SAFETY: `r0 + j - 1 < str_m.nruns`.
                let prev = unsafe { *str_m.keys.add(r0 + j - 1) };
                put_var(&mut encoded, (k as u64).wrapping_sub(prev as u64));
            }
            if (bflags & SIFT_PCK2_BLK_HAS_MULT) != 0 {
                // SAFETY: `r0 + j < str_m.nruns`.
                let mult = unsafe { *str_m.mults.add(r0 + j) };
                put_var(&mut encoded, mult - 1);
            }
        }
    }

    if !buf.is_null() {
        // SAFETY: resets caller's scratch `buf` and copies encoded bytes for compatibility.
        unsafe {
            (*buf).len = 0;
            (*buf).cursor = 0;
            if !(*buf).data.is_null() {
                *(*buf).data = 0;
            }
        }
        // SAFETY: appends encoded bytes to `buf`.
        crate::try_status!(unsafe { si_append(buf.cast::<c_void>(), &encoded, err) });
    }

    // SAFETY: reads `pool->len`.
    let data_off = unsafe { sift_f2a_scpool_len(pool) };
    let blk = SiftPairBlockV2C {
        first_member: str_m.members[0],
        data_off,
        data_len: encoded.len() as u32,
        nmembers: str_m.nmembers,
        flags: bflags,
    };
    if !encoded.is_empty() {
        // SAFETY: appends encoded block to `pool`.
        crate::try_status!(unsafe {
            sift_f2a_scpool_append(
                pool,
                encoded.as_ptr().cast::<c_void>(),
                encoded.len() as u64,
                err,
            )
        });
    }
    // SAFETY: appends `blk` to `*blocks`.
    unsafe {
        if *nblocks == *bcap {
            *bcap = if *bcap == 0 { 16 } else { *bcap * 2 };
            *blocks = repalloc_or_alloc(
                (*blocks).cast::<c_void>(),
                (*bcap as usize) * size_of::<SiftPairBlockV2C>(),
            )
            .cast::<SiftPairBlockV2C>();
        }
        *(*blocks).add(*nblocks as usize) = blk;
        *nblocks += 1;
    }
    str_m.nmembers = 0;
    str_m.nruns = 0;
    str_m.run_off[0] = 0;
    str_m.all_single = true;
    str_m.has_mult = false;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pck2_write_assembled`.
///
/// # Safety
/// `out`, `blocks` (for `nblocks`), and `pool` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pck2_write_assembled(
    out: *mut c_void,
    nmembers: u64,
    npairs: u64,
    any_mult: bool,
    blocks: *const SiftPairBlockV2C,
    nblocks: u64,
    pool: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hsz = size_of::<SiftPairCkptV2HdrC>() as u64;
    let bsz = size_of::<SiftPairBlockV2C>() as u64;
    let hdr = SiftPairCkptV2HdrC {
        magic: SIFT_PAIR_CKPT_V2_MAGIC,
        version: SIFT_PAIR_CKPT_V2_VER,
        flags: SIFT_PCK2_EXACT | if any_mult { SIFT_PCK2_MULT } else { 0 },
        nmembers,
        npairs,
        nblocks,
        blocks_off: hsz,
        data_off: hsz + nblocks * bsz,
    };
    // SAFETY: writes header.
    crate::try_status!(unsafe {
        sift_f2a_scope_write(out, ptr::from_ref(&hdr).cast::<c_void>(), hsz, err)
    });
    if nblocks > 0 {
        // SAFETY: writes block directory.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(out, blocks.cast::<c_void>(), nblocks * bsz, err)
        });
    }
    // SAFETY: streams pool payload if non-empty.
    let plen = unsafe { sift_f2a_scpool_len(pool) };
    if plen > 0 {
        let mut dsec = crate::f2a_cube_ffi::empty_section();
        // SAFETY: gets pool section and streams it.
        unsafe { sift_f2a_scpool_section(pool, &mut dsec) };
        // SAFETY: streams data payload.
        crate::try_status!(unsafe {
            sift_f2a_scope_stream_range(
                out,
                ptr::from_ref(&dsec).cast::<c_void>(),
                0,
                dsec.len,
                err,
            )
        });
    }
    // SAFETY: pads output to 8-byte alignment.
    unsafe { sift_f2a_scope_write_pad(out, err) }
}

/// FFI entrypoint for `sift_pck2_write_iter`.
///
/// # Safety
/// `out`, `it`, and `mcxt` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_write_iter(
    out: *mut c_void,
    it: *mut SiftPairIterC,
    mcxt: *mut HostMemCtx,
    pool_limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pck2(2) };
    let mut pool = [0u64; 184];
    // SAFETY: initializes temporary pool.
    crate::try_status!(unsafe {
        sift_f2a_scpool_init(pool.as_mut_ptr().cast::<c_void>(), mcxt, pool_limit, err)
    });
    let mut stage = SiftPck2StageC::default_empty();
    let mut blocks: *mut SiftPairBlockV2C = ptr::null_mut();
    let mut nblocks = 0u64;
    let mut bcap = 0u64;
    let mut total_members = 0u64;
    let mut total_pairs = 0u64;
    let mut any_mult = false;
    let mut have_cur = false;
    let mut cur_member = 0i64;
    let mut cur_start = 0u32;
    let mut status = SiftStatus::Ok;
    loop {
        // SAFETY: advances pair iterator `it`.
        let next_res = unsafe { pck2_iter_next_opt(it, err) };
        let run = match next_res {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(st) => {
                status = st;
                break;
            }
        };
        if have_cur && run.member != cur_member {
            let nd = stage.nruns - cur_start;
            if (stage.nmembers as usize) >= SIFT_PAIR_CKPT_V2_BLOCK as usize {
                status = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "pair checkpoint block capacity",
                );
                break;
            }
            stage.members[stage.nmembers as usize] = cur_member;
            stage.nmembers += 1;
            stage.run_off[stage.nmembers as usize] = stage.nruns;
            // SAFETY: `cur_start < stage.nruns`.
            let first_mult = unsafe { *stage.mults.add(cur_start as usize) };
            if nd != 1 || first_mult != 1 {
                stage.all_single = false;
            }
            total_members += 1;
            if u32::from(stage.nmembers) == SIFT_PAIR_CKPT_V2_BLOCK
                || stage.nruns >= PCK2_STAGE_RUNS
            {
                // SAFETY: flushes staged block.
                status = unsafe {
                    pck2_stage_flush_pool(
                        &mut stage,
                        pool.as_mut_ptr().cast::<c_void>(),
                        &mut blocks,
                        &mut nblocks,
                        &mut bcap,
                        &mut any_mult,
                        err,
                    )
                };
                if !status.is_ok() {
                    break;
                }
            }
            cur_start = stage.nruns;
        }
        if !have_cur || run.member != cur_member {
            have_cur = true;
            cur_member = run.member;
            cur_start = stage.nruns;
        }
        if stage.nruns + 1 > stage.rcap {
            let ncap = (stage.rcap * 2).max(stage.nruns + 1).max(64);
            // SAFETY: grows `stage.keys` and `stage.mults`.
            unsafe {
                stage.keys = repalloc_or_alloc(stage.keys.cast::<c_void>(), (ncap as usize) * 8)
                    .cast::<i64>();
                stage.mults = repalloc_or_alloc(stage.mults.cast::<c_void>(), (ncap as usize) * 8)
                    .cast::<u64>();
            }
            stage.rcap = ncap;
        }
        // SAFETY: `stage.nruns < stage.rcap`.
        unsafe {
            *stage.keys.add(stage.nruns as usize) = run.key;
            *stage.mults.add(stage.nruns as usize) = run.mult;
        }
        stage.nruns += 1;
        if run.mult > 1 {
            stage.has_mult = true;
        }
        total_pairs += run.mult;
    }

    if status.is_ok() && have_cur {
        let nd = stage.nruns - cur_start;
        if (stage.nmembers as usize) >= SIFT_PAIR_CKPT_V2_BLOCK as usize {
            status = set_err(
                err,
                SiftStatus::ErrInvariant,
                "pair checkpoint block capacity",
            );
        } else {
            stage.members[stage.nmembers as usize] = cur_member;
            stage.nmembers += 1;
            stage.run_off[stage.nmembers as usize] = stage.nruns;
            // SAFETY: `cur_start < stage.nruns`.
            let first_mult = unsafe { *stage.mults.add(cur_start as usize) };
            if nd != 1 || first_mult != 1 {
                stage.all_single = false;
            }
            total_members += 1;
            // SAFETY: flushes final staged block.
            status = unsafe {
                sift_rs_f2a_pck2_stage_flush(
                    &mut stage,
                    pool.as_mut_ptr().cast::<c_void>(),
                    ptr::null_mut(),
                    &mut blocks,
                    &mut nblocks,
                    &mut bcap,
                    &mut any_mult,
                    err,
                )
            };
        }
    }

    // SAFETY: writes assembled checkpoint and frees temporary buffers/pool.
    unsafe {
        pck2_finish_and_cleanup(
            status,
            out,
            total_members,
            total_pairs,
            any_mult,
            blocks,
            nblocks,
            stage.keys,
            stage.mults,
            pool.as_mut_ptr().cast::<c_void>(),
            err,
        )
    }
}

/// FFI entrypoint for `sift_pck2_write_pairs`.
///
/// # Safety
/// `out` and `pm` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_write_pairs(
    out: *mut c_void,
    pm: *const SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut handled = false;
    // SAFETY: uses probe's fast `write_pck2` if available.
    let st = unsafe { sift_f2a_pck2_probe_write(pm, out, &mut handled, err) };
    if !st.is_ok() || handled {
        return st;
    }
    let mut it: *mut SiftPairIterC = ptr::null_mut();
    // SAFETY: opens pairmap iterator.
    crate::try_status!(unsafe { sift_rs_f2a_spm_iter_open(pm, &mut it, err) });
    // SAFETY: gets current memory context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: writes checkpoint from iterator.
    let st = unsafe { sift_rs_f2a_pck2_write_iter(out, it, mcxt, SIFT_SCOPE_POOL_INLINE, err) };
    let mut eb_c = SiftErrBuf::zeroed();
    // SAFETY: closes iterator.
    let _ = unsafe { sift_f2a_pair_iter_close(it, &mut eb_c) };
    st
}

/// FFI entrypoint for `sift_pck2_find_block`.
///
/// # Safety
/// `s`, `h`, `bidx_out`, and `found_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_find_block(
    s: *const SiftScopeSectionC,
    h: *const SiftPairCkptV2HdrC,
    member: i64,
    bidx_out: *mut u64,
    blk_out: *mut SiftPairBlockV2C,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, borrows `h`, initializes `*found_out`.
    let hr = unsafe {
        sift_f2a_phase_visit_pck2(3);
        *found_out = false;
        &*h
    };
    let mut lo = 0u64;
    let mut hi = hr.nblocks;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut b = SiftPairBlockV2C::default();
        // SAFETY: reads block `mid`.
        crate::try_status!(unsafe { pck2_read_block(s, hr, mid, &mut b, err) });
        if b.first_member <= member {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `bidx_out` is valid.
    unsafe { *bidx_out = lo - 1 };
    if !blk_out.is_null() {
        // SAFETY: reads final block into `blk_out`.
        crate::try_status!(unsafe { pck2_read_block(s, hr, lo - 1, &mut *blk_out, err) });
    }
    // SAFETY: `found_out` is valid.
    unsafe { *found_out = true };
    SiftStatus::Ok
}
