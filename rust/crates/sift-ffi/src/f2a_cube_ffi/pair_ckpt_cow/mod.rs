//! Live Rust replacement for `src/col/f2/cube/pair_ckpt_cow.c`.
//!
//! CoW member-addressable `PairCheckpointV2` overlay, incremental
//! block-patching checkpoint publication, touched-key discovery, and node
//! entity collection.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::collections::HashSet;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    SIFT_PAIR_CKPT_V2_BLOCK, SIFT_PAIR_CKPT_V2_MAGIC, SIFT_PAIR_CKPT_V2_VER,
    SIFT_PCK2_BLK_HAS_MULT, SIFT_PCK2_BLK_SINGLETON, SIFT_PCK2_EXACT, SIFT_PCK2_MULT,
    SiftPairBlockV2C, SiftPairCkptV2HdrC, SiftPck2StageC, SiftScopeL1NodeC, SiftScopeMemberSpanC,
    SiftScopeMetaC, SiftScopePairMapC, SiftScopeSectionC, sift_f2a_bytes_read,
    sift_f2a_cow_call_scan_cb, sift_f2a_cow_init_probe, sift_f2a_cow_probe_scan_range,
    sift_f2a_cow_walk_touched, sift_f2a_mcxt_switch, sift_f2a_scope_stream_range,
    sift_f2a_scope_write, sift_f2a_scope_write_pad, sift_f2a_scpool_append_section,
    sift_f2a_scpool_close, sift_f2a_scpool_init, sift_f2a_scpool_len, sift_f2a_scpool_section,
    sift_f2a_scpool_write_init,
};
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_node_has_member;
use crate::f2a_cube_ffi::pair_ckpt::{
    pck2_read_block, sift_rs_f2a_pck2_find_block, sift_rs_f2a_pck2_pairmap,
    sift_rs_f2a_pck2_read_hdr, sift_rs_f2a_pck2_stage_flush, sift_rs_f2a_pck2_write_pairs,
};
use crate::f2a_cube_ffi::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_range_hits, sift_spm_has_repeat, spm_key_of_res,
    spm_member_at_res, spm_member_lower_bound_res, spm_ordinal_at_res,
};
use crate::f2a_cube_ffi::wire::WireCurC;
use crate::f2a_cube_ffi::{palloc, repalloc_or_alloc};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(super) unsafe fn for_each_member_span_in_range(
    pmr: &SiftScopePairMapC,
    lo: i64,
    hi: i64,
    err: *mut SiftErrBuf,
    mut on_span: impl FnMut(&SiftScopeMemberSpanC) -> SiftStatus,
) -> SiftStatus {
    let mut at = 0u32;
    // SAFETY: finds starting member ordinal in `pmr`.
    crate::try_status!(unsafe { spm_member_lower_bound_res(pmr, lo, &mut at, err) });
    while at < pmr.nmembers {
        let mut sp = SiftScopeMemberSpanC::default();
        // SAFETY: reads member span.
        crate::try_status!(unsafe { spm_member_at_res(pmr, at, &mut sp, err) });
        if sp.id > hi {
            break;
        }
        crate::try_status!(on_span(&sp));
        at += 1;
    }
    SiftStatus::Ok
}

pub(crate) mod write;

pub use write::{
    sift_f2a_cow_add_key_cb, sift_f2a_cow_node_ent_cb, sift_f2a_cow_touched_member_cb,
    sift_rs_f2a_cow_close, sift_rs_f2a_cow_materialize, sift_rs_f2a_cow_write_pck2,
    sift_rs_f2a_pck2_collect_node_ents, sift_rs_f2a_pck2_keys_touched,
    sift_rs_f2a_pck2_overlay_pairmap,
};

const COW_STAGE_RUNS: u32 = 4096;
const SIFT_SCOPE_POOL_INLINE: u64 = 16 * 1024 * 1024;

struct CowBlockBuf {
    members: [i64; SIFT_PAIR_CKPT_V2_BLOCK as usize],
    run_off: [u32; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
    nmembers: u16,
    keys: Vec<i64>,
    mults: Vec<u64>,
    npairs: u64,
}

impl CowBlockBuf {
    fn new() -> Self {
        Self {
            members: [0; SIFT_PAIR_CKPT_V2_BLOCK as usize],
            run_off: [0; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
            nmembers: 0,
            keys: Vec::new(),
            mults: Vec::new(),
            npairs: 0,
        }
    }
}

struct CowOverlayState {
    mcxt: *mut HostMemCtx,
    sec: SiftScopeSectionC,
    h: SiftPairCkptV2HdrC,
    edits: *mut SiftScopePairMapC,
    changed: Vec<i64>,
    cached_blk: u64,
    cblk: CowBlockBuf,
    raw_buf: Vec<u8>,
    cur_keys: Vec<i64>,
    mat_pool: [u64; 184],
    mat_sec: SiftScopeSectionC,
    has_mat: bool,
}

unsafe fn cow_decode_block(
    s: *const SiftScopeSectionC,
    h: &SiftPairCkptV2HdrC,
    bidx: u64,
    raw_buf: &mut Vec<u8>,
    out: &mut CowBlockBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut blk = SiftPairBlockV2C::default();
    // SAFETY: reads block descriptor.
    crate::try_status!(unsafe { pck2_read_block(s, h, bidx, &mut blk, err) });
    let dlen = blk.data_len as usize;
    raw_buf.resize(dlen, 0);
    if dlen > 0 {
        // SAFETY: reads block payload.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                s.cast::<c_void>(),
                h.data_off + blk.data_off,
                dlen as u64,
                raw_buf.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
    }
    let mut cur = WireCurC::from_raw(raw_buf.as_ptr().cast::<core::ffi::c_char>(), dlen);
    let mut cur_mem = blk.first_member;
    let singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
    let has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
    out.nmembers = blk.nmembers;
    out.keys.clear();
    out.mults.clear();
    out.npairs = 0;
    out.run_off[0] = 0;
    for i in 0..(blk.nmembers as usize) {
        if cur.bad {
            break;
        }
        cur_mem = if i > 0 {
            (cur_mem as u64).wrapping_add(cur.get_var()) as i64
        } else {
            blk.first_member
        };
        out.members[i] = cur_mem;
        let nd = if singleton { 1 } else { cur.get_var() };
        let mut k = 0i64;
        for j in 0..nd {
            if cur.bad {
                break;
            }
            let mult =
                crate::f2a_cube_ffi::pair_ckpt::pck2_decode_key_mult(&mut cur, j, has_mult, &mut k);
            out.keys.push(k);
            out.mults.push(mult);
            out.npairs += mult;
        }
        out.run_off[i + 1] = out.keys.len() as u32;
    }
    if cur.bad || cur.rem() != 0 {
        return crate::f2a_cube_ffi::set_err(
            err,
            SiftStatus::ErrInvariant,
            "invalid pair checkpoint block",
        );
    }
    SiftStatus::Ok
}

impl CowOverlayState {
    unsafe fn ensure_cached_blk(&mut self, bidx: u64, err: *mut SiftErrBuf) -> SiftStatus {
        if self.cached_blk == bidx {
            return SiftStatus::Ok;
        }
        // SAFETY: decodes block into `self.cblk`.
        let st = unsafe {
            cow_decode_block(
                &self.sec,
                &self.h,
                bidx,
                &mut self.raw_buf,
                &mut self.cblk,
                err,
            )
        };
        if st.is_ok() {
            self.cached_blk = bidx;
        }
        st
    }
}

/// Probe callback for `Pck2OverlayProbe.lookup_member`.
///
/// # Safety
/// `arg`, `first`, `end`, and `found_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_cow_lookup_member(
    arg: *mut c_void,
    member: i64,
    first: *mut u64,
    end: *mut u64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` and `found_out` are valid.
    let p = unsafe {
        *found_out = false;
        &mut *arg.cast::<CowOverlayState>()
    };
    p.cur_keys.clear();
    if !p.changed.is_empty() && p.changed.binary_search(&member).is_ok() {
        if !p.edits.is_null() {
            // SAFETY: collects owner keys in `p.edits`.
            let st = unsafe {
                crate::f2a_cube_ffi::pairmap::for_each_owner_key(p.edits, member, err, |kv| {
                    p.cur_keys.push(kv);
                    SiftStatus::Ok
                })
            };
            crate::try_status!(st);
        }
        // SAFETY: writes outputs.
        unsafe {
            *first = 0;
            *end = p.cur_keys.len() as u64;
            *found_out = !p.cur_keys.is_empty();
        }
        return SiftStatus::Ok;
    }
    // SAFETY: locates block containing `member`.
    let bidx = match unsafe {
        crate::f2a_cube_ffi::pair_ckpt::pck2_find_block_opt(&p.sec, &p.h, member, err)
    } {
        Ok(Some(v)) => v,
        Ok(None) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    // SAFETY: ensures block `bidx` is decoded.
    crate::try_status!(unsafe { p.ensure_cached_blk(bidx, err) });
    let ms = &p.cblk.members[..p.cblk.nmembers as usize];
    let Ok(lo) = ms.binary_search(&member) else {
        return SiftStatus::Ok;
    };
    let r0 = p.cblk.run_off[lo] as usize;
    let r1 = p.cblk.run_off[lo + 1] as usize;
    for r in r0..r1 {
        let k = p.cblk.keys[r];
        let mult = p.cblk.mults[r];
        for _ in 0..mult {
            p.cur_keys.push(k);
        }
    }
    // SAFETY: writes outputs.
    unsafe {
        *first = 0;
        *end = p.cur_keys.len() as u64;
        *found_out = !p.cur_keys.is_empty();
    }
    SiftStatus::Ok
}

/// Probe callback for `Pck2OverlayProbe.ordinal_at`.
pub extern "C" fn sift_rs_f2a_cow_ordinal_at(_arg: *mut c_void, pos: u64) -> u32 {
    pos as u32
}

/// Probe callback for `Pck2OverlayProbe.key_at`.
///
/// # Safety
/// `arg` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_cow_key_at(arg: *mut c_void, pos: u32) -> i64 {
    // SAFETY: `arg` is valid.
    let p = unsafe { &*arg.cast::<CowOverlayState>() };
    p.cur_keys[pos as usize]
}

unsafe fn cow_walk_blocks_range(
    p: &mut CowOverlayState,
    lo: i64,
    hi: i64,
    err: *mut SiftErrBuf,
    mut on_block: impl FnMut(&CowOverlayState) -> Result<bool, SiftStatus>,
) -> SiftStatus {
    if p.h.nblocks == 0 {
        return SiftStatus::Ok;
    }
    let mut bidx = 0u64;
    let mut found = false;
    // SAFETY: finds starting block.
    crate::try_status!(unsafe {
        sift_rs_f2a_pck2_find_block(
            &p.sec,
            &p.h,
            lo,
            &mut bidx,
            ptr::null_mut(),
            &mut found,
            err,
        )
    });
    if !found {
        bidx = 0;
    }
    while bidx < p.h.nblocks {
        let mut blk = SiftPairBlockV2C::default();
        // SAFETY: reads block descriptor.
        crate::try_status!(unsafe { pck2_read_block(&p.sec, &p.h, bidx, &mut blk, err) });
        if blk.first_member > hi {
            return SiftStatus::Ok;
        }
        // SAFETY: decodes block `bidx`.
        crate::try_status!(unsafe { p.ensure_cached_blk(bidx, err) });
        match on_block(p) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        bidx += 1;
    }
    SiftStatus::Ok
}

/// Probe callback for `Pck2OverlayProbe.range_hits`.
///
/// # Safety
/// `arg` and `hit_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_cow_range_hits(
    arg: *mut c_void,
    lo: i64,
    hi: i64,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` and `hit_out` are valid.
    let p = unsafe {
        *hit_out = false;
        &mut *arg.cast::<CowOverlayState>()
    };
    if !p.edits.is_null() {
        let mut h = false;
        // SAFETY: checks `p.edits` range.
        crate::try_status!(unsafe { sift_rs_f2a_spm_range_hits(p.edits, lo, hi, &mut h, err) });
        if h {
            // SAFETY: `hit_out` is valid.
            unsafe { *hit_out = true };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: walks cached blocks in `[lo, hi]`.
    unsafe {
        cow_walk_blocks_range(p, lo, hi, err, |p| {
            for &m in &p.cblk.members[..p.cblk.nmembers as usize] {
                if m > hi {
                    return Ok(false);
                }
                if m >= lo && p.changed.binary_search(&m).is_err() {
                    // SAFETY: `hit_out` is valid.
                    *hit_out = true;
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}

/// Probe callback for `Pck2OverlayProbe.scan_range`.
///
/// # Safety
/// `arg` and `cb` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_cow_scan_range(
    arg: *mut c_void,
    lo: i64,
    hi: i64,
    cb: *const c_void,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` is valid.
    let p = unsafe { &mut *arg.cast::<CowOverlayState>() };
    if !p.edits.is_null() {
        // SAFETY: `p.edits` is valid.
        let edr = unsafe { &*p.edits };
        // SAFETY: visits edited members in `[lo, hi]`.
        let st = unsafe {
            for_each_member_span_in_range(edr, lo, hi, err, |sp| {
                for j in sp.first..sp.end {
                    let mut ord = 0u32;
                    // SAFETY: reads ordinal.
                    crate::try_status!(spm_ordinal_at_res(edr, j, &mut ord, err));
                    let mut kv = 0i64;
                    // SAFETY: reads key.
                    crate::try_status!(spm_key_of_res(edr, ord, &mut kv, err));
                    // SAFETY: invokes scan callback.
                    crate::try_status!(sift_f2a_cow_call_scan_cb(cb, ctx, sp.id, kv, err));
                }
                SiftStatus::Ok
            })
        };
        crate::try_status!(st);
    }
    // SAFETY: walks cached blocks in `[lo, hi]`.
    unsafe {
        cow_walk_blocks_range(p, lo, hi, err, |p| {
            for i in 0..(p.cblk.nmembers as usize) {
                let m = p.cblk.members[i];
                if m > hi {
                    return Ok(false);
                }
                if m < lo || p.changed.binary_search(&m).is_ok() {
                    continue;
                }
                let r0 = p.cblk.run_off[i] as usize;
                let r1 = p.cblk.run_off[i + 1] as usize;
                for r in r0..r1 {
                    let k = p.cblk.keys[r];
                    let mult = p.cblk.mults[r];
                    for _ in 0..mult {
                        // SAFETY: invokes scan callback.
                        let st = sift_f2a_cow_call_scan_cb(cb, ctx, m, k, err);
                        if !st.is_ok() {
                            return Err(st);
                        }
                    }
                }
            }
            Ok(true)
        })
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn cow_stage_emit_member(
    st: &mut SiftPck2StageC,
    member: i64,
    keys: &[i64],
    mults: &[u64],
    pool: *mut c_void,
    blocks: &mut *mut SiftPairBlockV2C,
    nblocks: &mut u64,
    bcap: &mut u64,
    any_mult: &mut bool,
    new_members: &mut u64,
    new_pairs: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nr = keys.len() as u32;
    if nr == 0 {
        return SiftStatus::Ok;
    }
    if u32::from(st.nmembers) == SIFT_PAIR_CKPT_V2_BLOCK
        || (st.nmembers > 0 && st.nruns + nr > COW_STAGE_RUNS)
    {
        // SAFETY: flushes staged block.
        crate::try_status!(unsafe {
            sift_rs_f2a_pck2_stage_flush(
                st,
                pool,
                ptr::null_mut(),
                blocks,
                nblocks,
                bcap,
                any_mult,
                err,
            )
        });
    }
    let start = st.nruns;
    if st.nruns + nr > st.rcap {
        let ncap = (st.rcap * 2).max(st.nruns + nr).max(64);
        // SAFETY: grows stage arrays.
        unsafe {
            st.keys =
                repalloc_or_alloc(st.keys.cast::<c_void>(), (ncap as usize) * 8).cast::<i64>();
            st.mults =
                repalloc_or_alloc(st.mults.cast::<c_void>(), (ncap as usize) * 8).cast::<u64>();
        }
        st.rcap = ncap;
    }
    for j in 0..(nr as usize) {
        // SAFETY: `st.nruns < st.rcap`.
        unsafe {
            *st.keys.add(st.nruns as usize) = keys[j];
            *st.mults.add(st.nruns as usize) = mults[j];
        }
        st.nruns += 1;
        if mults[j] > 1 {
            st.has_mult = true;
        }
        *new_pairs += mults[j];
    }
    st.members[st.nmembers as usize] = member;
    st.nmembers += 1;
    st.run_off[st.nmembers as usize] = st.nruns;
    // SAFETY: `start < st.nruns`.
    if nr != 1 || unsafe { *st.mults.add(start as usize) } != 1 {
        st.all_single = false;
    }
    *new_members += 1;
    if u32::from(st.nmembers) == SIFT_PAIR_CKPT_V2_BLOCK || st.nruns >= COW_STAGE_RUNS {
        // SAFETY: flushes full block.
        return unsafe {
            sift_rs_f2a_pck2_stage_flush(
                st,
                pool,
                ptr::null_mut(),
                blocks,
                nblocks,
                bcap,
                any_mult,
                err,
            )
        };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn cow_emit_edited_member(
    p: &CowOverlayState,
    member: i64,
    st: &mut SiftPck2StageC,
    pool: *mut c_void,
    blocks: &mut *mut SiftPairBlockV2C,
    nblocks: &mut u64,
    bcap: &mut u64,
    any_mult: &mut bool,
    ek: &mut Vec<i64>,
    em: &mut Vec<u64>,
    new_members: &mut u64,
    new_pairs: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if p.edits.is_null() {
        return SiftStatus::Ok;
    }
    ek.clear();
    em.clear();
    // SAFETY: collects edited owner keys for `member`.
    let s = unsafe {
        crate::f2a_cube_ffi::pairmap::for_each_owner_key(p.edits, member, err, |k| {
            if ek.last().copied() == Some(k) {
                if let Some(last_m) = em.last_mut() {
                    *last_m += 1;
                }
            } else {
                ek.push(k);
                em.push(1);
            }
            SiftStatus::Ok
        })
    };
    crate::try_status!(s);
    // SAFETY: emits member runs into staged block.
    unsafe {
        cow_stage_emit_member(
            st,
            member,
            ek,
            em,
            pool,
            blocks,
            nblocks,
            bcap,
            any_mult,
            new_members,
            new_pairs,
            err,
        )
    }
}
