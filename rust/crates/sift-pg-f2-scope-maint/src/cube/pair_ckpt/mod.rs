use crate::f2::cube::abi::{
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
use crate::f2::cube::pairmap::{
    spm_key_of_res, spm_member_at_res, spm_member_lower_bound_res, spm_ordinal_at_res,
};
use crate::f2::cube::route::ent_route_view_open_inner;
use crate::f2::cube::wire::{WireCurC, put_var, si_append, wire_unzig, wire_zig};
use crate::f2::cube::{palloc, pfree, repalloc_or_alloc, set_err, set_err_hint};
use crate::host::sift_host_current_mcxt;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use std::collections::HashSet;
pub(super) unsafe fn pck2_iter_next_opt(
    it: *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> Result<Option<SiftPairRunC>, SiftStatus> {
    unsafe {
        crate::f2::cube::read_init_opt(|run, more| {
            crate::status_of(err, sift_f2a_pair_iter_next(it, run, more))
        })
    }
}
pub(super) unsafe fn pck2_begin_open<T>(
    s: *const SiftScopeSectionC,
    phase: u32,
    out: *mut *mut T,
    err: &mut SiftErrBuf,
) -> Result<Option<SiftPairCkptV2HdrC>, SiftStatus> {
    unsafe {
        sift_f2a_phase_visit_pck2(phase);
        *out = ptr::null_mut();
        pck2_read_hdr_opt(s, err)
    }
}
pub(super) unsafe fn pck2_read_hdr_opt(
    s: *const SiftScopeSectionC,
    err: &mut SiftErrBuf,
) -> Result<Option<SiftPairCkptV2HdrC>, SiftStatus> {
    unsafe {
        crate::f2::cube::read_init_opt(|out, ok| {
            crate::status_of(err, sift_rs_f2a_pck2_read_hdr(s, out, ok))
        })
    }
}
pub(crate) unsafe fn pck2_stage_flush_pool(
    stage: &mut SiftPck2StageC,
    pool: *mut crate::cube::abi::SiftScopePoolC,
    blocks: &mut *mut SiftPairBlockV2C,
    nblocks: &mut u64,
    bcap: &mut u64,
    any_mult: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_pck2_stage_flush(
            stage,
            pool,
            ptr::null_mut(),
            blocks,
            nblocks,
            bcap,
            any_mult,
        )
    }
}
pub(crate) unsafe fn pck2_find_block_opt(
    s: *const SiftScopeSectionC,
    h: &SiftPairCkptV2HdrC,
    member: i64,
    err: &mut SiftErrBuf,
) -> Result<Option<u64>, SiftStatus> {
    if h.nblocks == 0 {
        return Ok(None);
    }
    let (mut bidx, mut found) = (0u64, false);
    crate::check_status(unsafe {
        crate::status_of(
            err,
            sift_rs_f2a_pck2_find_block(s, h, member, &mut bidx, ptr::null_mut(), &mut found),
        )
    })?;
    Ok(found.then_some(bidx))
}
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
pub(crate) unsafe fn pck2_finish_and_cleanup(
    mut status: SiftStatus,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    total_members: u64,
    total_pairs: u64,
    any_mult: bool,
    blocks: *mut SiftPairBlockV2C,
    nblocks: u64,
    stage_keys: *mut i64,
    stage_mults: *mut u64,
    pool: *mut crate::cube::abi::SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if status.is_ok() {
            status = crate::status_of(
                err,
                sift_rs_f2a_pck2_write_assembled(
                    out,
                    total_members,
                    total_pairs,
                    any_mult,
                    blocks,
                    nblocks,
                    pool,
                ),
            );
        }
        pfree(blocks);
        pfree(stage_keys);
        pfree(stage_mults);
        let mut eb_c = SiftErrBuf::default();
        let _ = crate::status_of(&mut eb_c, sift_f2a_scpool_close(pool, false));
        status
    })
}
pub(crate) mod iter;
pub(crate) mod view;
pub use iter::{sift_rs_f2a_pck2_iter_open, sift_rs_f2a_spm_iter_open};
pub use view::sift_rs_f2a_pck2_pairmap;
const PCK2_STAGE_RUNS: u32 = 4096;
use crate::f2::cube::common::SIFT_SCOPE_POOL_INLINE;
pub unsafe fn sift_rs_f2a_pck2_read_hdr(
    s: *const SiftScopeSectionC,
    h: *mut SiftPairCkptV2HdrC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sr, hr) = {
            *ok_out = false;
            (&*s, &mut *h)
        };
        let hsz = size_of::<SiftPairCkptV2HdrC>() as u64;
        if sr.len < hsz {
            return Ok(());
        }
        sift_f2a_bytes_read(s, 0, hsz, h.cast())?;
        if hr.magic != SIFT_PAIR_CKPT_V2_MAGIC
            || hr.version != SIFT_PAIR_CKPT_V2_VER
            || (hr.flags & !(SIFT_PCK2_EXACT | SIFT_PCK2_MULT)) != 0
            || hr.blocks_off != hsz
            || hr.blocks_off > sr.len
        {
            return Ok(());
        }
        let bsz = size_of::<SiftPairBlockV2C>() as u64;
        let max_blocks = (sr.len - hr.blocks_off) / bsz;
        if hr.nblocks > max_blocks {
            return Ok(());
        }
        if hr.data_off != hr.blocks_off + hr.nblocks * bsz || hr.data_off > sr.len {
            return Ok(());
        }
        let ok = if hr.nmembers == 0 {
            hr.nblocks == 0 && hr.npairs == 0
        } else {
            hr.nblocks > 0
        };
        *ok_out = ok;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn pck2_read_block(
    s: *const SiftScopeSectionC,
    h: &SiftPairCkptV2HdrC,
    idx: u64,
    blk: &mut SiftPairBlockV2C,
) -> Result<(), sift_host::SiftError> {
    let bsz = size_of::<SiftPairBlockV2C>() as u64;
    unsafe { sift_f2a_bytes_read(s, h.blocks_off + idx * bsz, bsz, ptr::from_mut(blk).cast()) }
}
pub unsafe fn sift_rs_f2a_pck2_check(
    s: *const SiftScopeSectionC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let sr = {
            sift_f2a_phase_visit_pck2(0);
            *ok_out = false;
            &*s
        };
        let (mut h, mut hok) = (SiftPairCkptV2HdrC::default(), false);
        let st = crate::status_of(err, sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut hok));
        if !st.is_ok() || !hok {
            return st;
        }
        let data_cap = sr.len - h.data_off;
        let (mut sum_mem, mut prev_first) = (0u64, 0i64);
        for i in 0..h.nblocks {
            let mut blk = SiftPairBlockV2C::default();
            crate::try_status!(crate::status_of(err, pck2_read_block(s, &h, i, &mut blk)));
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
        *ok_out = sum_mem == h.nmembers;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_pck2_exact(
    s: *const SiftScopeSectionC,
    exact_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, mut ok) = (SiftPairCkptV2HdrC::default(), false);
        sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut ok)?;
        *exact_out = ok && (h.flags & SIFT_PCK2_EXACT) != 0;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_stage_flush(
    st: &mut SiftPck2StageC,
    pool: *mut crate::cube::abi::SiftScopePoolC,
    buf: *mut StringInfoDataC,
    blocks: &mut *mut SiftPairBlockV2C,
    nblocks: &mut u64,
    bcap: &mut u64,
    any_mult: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let str_m = {
            sift_f2a_phase_visit_pck2(1);
            &mut *st
        };
        if str_m.nmembers == 0 {
            return Ok(());
        }
        let mut bflags = 0u16;
        if str_m.all_single {
            bflags |= SIFT_PCK2_BLK_SINGLETON;
        }
        if str_m.has_mult {
            bflags |= SIFT_PCK2_BLK_HAS_MULT;
            *any_mult = true;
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
                let k = *str_m.keys.add(r0 + j);
                if j == 0 {
                    put_var(&mut encoded, wire_zig(k));
                } else {
                    let prev = *str_m.keys.add(r0 + j - 1);
                    put_var(&mut encoded, (k as u64).wrapping_sub(prev as u64));
                }
                if (bflags & SIFT_PCK2_BLK_HAS_MULT) != 0 {
                    let mult = *str_m.mults.add(r0 + j);
                    put_var(&mut encoded, mult - 1);
                }
            }
        }
        if !buf.is_null() {
            (*buf).len = 0;
            (*buf).cursor = 0;
            if !(*buf).data.is_null() {
                *(*buf).data = 0;
            }
            crate::call_host_ptr(|err| si_append(buf.cast(), &encoded, err))?;
        }
        let data_off = sift_f2a_scpool_len(pool);
        let blk = SiftPairBlockV2C {
            first_member: str_m.members[0],
            data_off,
            data_len: encoded.len() as u32,
            nmembers: str_m.nmembers,
            flags: bflags,
        };
        if !encoded.is_empty() {
            sift_f2a_scpool_append(pool, encoded.as_ptr().cast(), encoded.len() as u64)?;
        }
        if *nblocks == *bcap {
            *bcap = if *bcap == 0 { 16 } else { *bcap * 2 };
            *blocks = repalloc_or_alloc(
                (*blocks).cast(),
                (*bcap as usize) * size_of::<SiftPairBlockV2C>(),
            )
            .cast::<SiftPairBlockV2C>();
        }
        *(*blocks).add(*nblocks as usize) = blk;
        *nblocks += 1;
        str_m.nmembers = 0;
        str_m.nruns = 0;
        str_m.run_off[0] = 0;
        str_m.all_single = true;
        str_m.has_mult = false;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_write_assembled(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    nmembers: u64,
    npairs: u64,
    any_mult: bool,
    blocks: *const SiftPairBlockV2C,
    nblocks: u64,
    pool: *mut crate::cube::abi::SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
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
    crate::call_host_ptr(|err| unsafe {
        crate::status_of(
            err,
            sift_f2a_scope_write(out, ptr::from_ref(&hdr).cast(), hsz),
        )
    })?;
    if nblocks > 0 {
        crate::call_host_ptr(|err| unsafe {
            crate::status_of(err, sift_f2a_scope_write(out, blocks.cast(), nblocks * bsz))
        })?;
    }
    let plen = unsafe { sift_f2a_scpool_len(pool) };
    if plen > 0 {
        let mut dsec = crate::f2::cube::empty_section();
        unsafe { sift_f2a_scpool_section(pool, &mut dsec) };
        crate::call_host_ptr(|err| unsafe {
            crate::status_of(
                err,
                sift_f2a_scope_stream_range(out, ptr::from_ref(&dsec), 0, dsec.len),
            )
        })?;
    }
    unsafe { sift_f2a_scope_write_pad(out) }
}
pub unsafe fn sift_rs_f2a_pck2_write_iter(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    it: *mut SiftPairIterC,
    mcxt: *mut HostMemCtx,
    pool_limit: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        sift_f2a_phase_visit_pck2(2);
        let mut pool = [0u64; 184];
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_scpool_init(pool.as_mut_ptr().cast(), mcxt, pool_limit)
        ));
        let mut stage = SiftPck2StageC::default_empty();
        let mut blocks: *mut SiftPairBlockV2C = ptr::null_mut();
        let (mut nblocks, mut bcap, mut total_members) = (0u64, 0u64, 0u64);
        let (mut total_pairs, mut any_mult, mut have_cur) = (0u64, false, false);
        let (mut cur_member, mut cur_start) = (0i64, 0u32);
        let mut status = SiftStatus::Ok;
        loop {
            let next_res = pck2_iter_next_opt(it, err);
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
                let first_mult = *stage.mults.add(cur_start as usize);
                if nd != 1 || first_mult != 1 {
                    stage.all_single = false;
                }
                total_members += 1;
                if u32::from(stage.nmembers) == SIFT_PAIR_CKPT_V2_BLOCK
                    || stage.nruns >= PCK2_STAGE_RUNS
                {
                    status = crate::status_of(
                        err,
                        pck2_stage_flush_pool(
                            &mut stage,
                            pool.as_mut_ptr().cast(),
                            &mut blocks,
                            &mut nblocks,
                            &mut bcap,
                            &mut any_mult,
                        ),
                    );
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
                stage.keys =
                    repalloc_or_alloc(stage.keys.cast(), (ncap as usize) * 8).cast::<i64>();
                stage.mults =
                    repalloc_or_alloc(stage.mults.cast(), (ncap as usize) * 8).cast::<u64>();
                stage.rcap = ncap;
            }
            *stage.keys.add(stage.nruns as usize) = run.key;
            *stage.mults.add(stage.nruns as usize) = run.mult;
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
                let first_mult = *stage.mults.add(cur_start as usize);
                if nd != 1 || first_mult != 1 {
                    stage.all_single = false;
                }
                total_members += 1;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_pck2_stage_flush(
                        &mut stage,
                        pool.as_mut_ptr().cast(),
                        ptr::null_mut(),
                        &mut blocks,
                        &mut nblocks,
                        &mut bcap,
                        &mut any_mult,
                    ),
                );
            }
        }
        crate::status_of(
            err,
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
                pool.as_mut_ptr().cast(),
            ),
        )
    })
}
pub unsafe fn sift_rs_f2a_pck2_write_pairs(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    pm: *const SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut handled = false;
        let st = crate::status_of(err, sift_f2a_pck2_probe_write(pm, out, &mut handled));
        if !st.is_ok() || handled {
            return st;
        }
        let mut it = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_spm_iter_open(pm, &mut it)
        ));
        let mcxt = sift_host_current_mcxt();
        let st = crate::status_of(
            err,
            sift_rs_f2a_pck2_write_iter(out, it, mcxt, SIFT_SCOPE_POOL_INLINE),
        );
        let mut eb_c = SiftErrBuf::default();
        let _ = crate::status_of(&mut eb_c, sift_f2a_pair_iter_close(it));
        st
    })
}
pub unsafe fn sift_rs_f2a_pck2_find_block(
    s: *const SiftScopeSectionC,
    h: &SiftPairCkptV2HdrC,
    member: i64,
    bidx_out: &mut u64,
    blk_out: *mut SiftPairBlockV2C,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hr = {
            sift_f2a_phase_visit_pck2(3);
            *found_out = false;
            h
        };
        let (mut lo, mut hi) = (0u64, hr.nblocks);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut b = SiftPairBlockV2C::default();
            pck2_read_block(s, hr, mid, &mut b)?;
            if b.first_member <= member {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return Ok(());
        }
        *bidx_out = lo - 1;
        if !blk_out.is_null() {
            pck2_read_block(s, hr, lo - 1, &mut *blk_out)?;
        }
        *found_out = true;
        Ok(())
    }
}
