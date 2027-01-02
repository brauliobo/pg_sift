use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_ENT_ROUTE_MULTI, SIFT_PAIR_CKPT_V2_BLOCK, SIFT_PAIR_CKPT_V2_MAGIC, SIFT_PAIR_CKPT_V2_VER,
    SIFT_PCK2_BLK_HAS_MULT, SIFT_PCK2_BLK_SINGLETON, SIFT_PCK2_EXACT, SIFT_PCK2_MULT, SiftPairBlockV2C,
    SiftPairCkptV2HdrC, SiftPairRunC, SiftPck2StageC, SiftRouteViewC, SiftScopeMemberSpanC, SiftScopeMetaC,
    SiftScopePairMapC, SiftScopePoolC, sift_f2a_pck2_init_probe, sift_f2a_pck2_probe_write, sift_f2a_phase_visit_pck2,
    sift_f2a_scope_stream_range,
};
use crate::f2::cube::pairmap::{spm_key_of_res, spm_member_at_res, spm_member_lower_bound_res, spm_ordinal_at_res};
use crate::f2::cube::pool::sift_scpool_close;
use crate::f2::cube::route::ent_route_view_open_inner;
use crate::f2::cube::wire::{WireCursor, put_var, wire_unzig, wire_zig};
use crate::host::sift_host_current_mcxt;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
use std::collections::HashSet;
pub(super) fn pck2_read_hdr_opt(s: Section<'_>) -> Result<Option<SiftPairCkptV2HdrC>, sift_host::SiftError> {
    unsafe { crate::f2::cube::read_init_opt(|out, ok| sift_rs_f2a_pck2_read_hdr(s, out, &mut *ok)) }
}
pub(in crate::cube) fn pck2_find_block_opt(
    s: Section<'_>,
    h: &SiftPairCkptV2HdrC,
    member: i64,
) -> Result<Option<u64>, sift_host::SiftError> {
    if h.nblocks == 0 {
        return Ok(None);
    }
    let (mut bidx, mut found) = (0u64, false);
    {
        sift_rs_f2a_pck2_find_block(s, h, member, &mut bidx, None, &mut found)?;
    }
    Ok(found.then_some(bidx))
}
#[inline]
pub(crate) fn pck2_decode_key_mult(cur: &mut WireCursor<'_>, j: u64, has_mult: bool, key: &mut i64) -> u64 {
    *key = if j == 0 { wire_unzig(cur.get_var()) } else { (*key as u64).wrapping_add(cur.get_var()) as i64 };
    if has_mult { cur.get_var() + 1 } else { 1 }
}
pub(crate) fn pck2_finish_and_cleanup(
    mut status: Result<(), sift_host::SiftError>,
    out: &mut dyn ScopeOut,
    total_members: u64,
    total_pairs: u64,
    any_mult: bool,
    blocks: &[SiftPairBlockV2C],
    _stage: SiftPck2StageC,
    pool: &mut SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
    if status.is_ok() {
        status = sift_rs_f2a_pck2_write_assembled(out, total_members, total_pairs, any_mult, blocks, pool);
    }
    sift_scpool_close(pool);
    status
}
pub(crate) mod iter;
pub(crate) mod view;
pub(crate) use iter::{PairIter, pck2_iter_open, spm_iter_open};
pub use view::sift_rs_f2a_pck2_pairmap;
const PCK2_STAGE_RUNS: u32 = 4096;
use crate::f2::cube::common::SIFT_SCOPE_POOL_INLINE;
pub unsafe fn sift_rs_f2a_pck2_read_hdr(
    s: Section<'_>,
    h: *mut SiftPairCkptV2HdrC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sr, hr) = {
            *ok_out = false;
            (&s, &mut *h)
        };
        let hsz = size_of::<SiftPairCkptV2HdrC>() as u64;
        if sr.len() < hsz {
            return Ok(());
        }
        s.read_slice(0, core::slice::from_mut(hr))?;
        if hr.magic != SIFT_PAIR_CKPT_V2_MAGIC
            || hr.version != SIFT_PAIR_CKPT_V2_VER
            || (hr.flags & !(SIFT_PCK2_EXACT | SIFT_PCK2_MULT)) != 0
            || hr.blocks_off != hsz
            || hr.blocks_off > sr.len()
        {
            return Ok(());
        }
        let bsz = size_of::<SiftPairBlockV2C>() as u64;
        let max_blocks = (sr.len() - hr.blocks_off) / bsz;
        if hr.nblocks > max_blocks {
            return Ok(());
        }
        if hr.data_off != hr.blocks_off + hr.nblocks * bsz || hr.data_off > sr.len() {
            return Ok(());
        }
        let ok = if hr.nmembers == 0 { hr.nblocks == 0 && hr.npairs == 0 } else { hr.nblocks > 0 };
        *ok_out = ok;
        Ok(())
    }
}
#[inline]
pub(in crate::cube) fn pck2_read_block(
    s: Section<'_>,
    h: &SiftPairCkptV2HdrC,
    idx: u64,
    blk: &mut SiftPairBlockV2C,
) -> Result<(), sift_host::SiftError> {
    let bsz = size_of::<SiftPairBlockV2C>() as u64;
    s.read(h.blocks_off + idx * bsz).map(|v| *blk = v)
}
pub fn sift_rs_f2a_pck2_check(s: Section<'_>) -> Result<bool, SiftError> {
    unsafe {
        sift_f2a_phase_visit_pck2(0);
        let (mut h, mut hok) = (SiftPairCkptV2HdrC::default(), false);
        sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut hok)?;
        if !hok {
            return Ok(false);
        }
        let data_cap = s.len() - h.data_off;
        let (mut sum_mem, mut prev_first) = (0u64, 0i64);
        for i in 0..h.nblocks {
            let mut blk = SiftPairBlockV2C::default();
            pck2_read_block(s, &h, i, &mut blk)?;
            if blk.nmembers == 0
                || u32::from(blk.nmembers) > SIFT_PAIR_CKPT_V2_BLOCK
                || (blk.flags & !(SIFT_PCK2_BLK_SINGLETON | SIFT_PCK2_BLK_HAS_MULT)) != 0
                || blk.data_off > data_cap
                || u64::from(blk.data_len) > data_cap - blk.data_off
            {
                return Ok(false);
            }
            if i > 0 && blk.first_member <= prev_first {
                return Ok(false);
            }
            prev_first = blk.first_member;
            sum_mem += u64::from(blk.nmembers);
        }
        Ok(sum_mem == h.nmembers)
    }
}
pub fn sift_rs_f2a_pck2_exact(s: Section<'_>, exact_out: &mut bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut h, mut ok) = (SiftPairCkptV2HdrC::default(), false);
        sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut ok)?;
        *exact_out = ok && (h.flags & SIFT_PCK2_EXACT) != 0;
        Ok(())
    }
}
pub(crate) fn sift_rs_f2a_pck2_stage_flush(
    st: &mut SiftPck2StageC,
    pool: &mut crate::cube::abi::SiftScopePoolC,
    blocks: &mut Vec<SiftPairBlockV2C>,
    any_mult: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_f2a_phase_visit_pck2(1);
    if st.nmembers == 0 {
        return Ok(());
    }
    let mut bflags = 0u16;
    if st.all_single {
        bflags |= SIFT_PCK2_BLK_SINGLETON;
    }
    if st.has_mult {
        bflags |= SIFT_PCK2_BLK_HAS_MULT;
        *any_mult = true;
    }
    let mut encoded = Vec::with_capacity(1024);
    for i in 0..(st.nmembers as usize) {
        let r0 = st.run_off[i] as usize;
        let r1 = st.run_off[i + 1] as usize;
        let nd = r1 - r0;
        if i > 0 {
            put_var(&mut encoded, (st.members[i] as u64).wrapping_sub(st.members[i - 1] as u64));
        }
        if (bflags & SIFT_PCK2_BLK_SINGLETON) == 0 {
            put_var(&mut encoded, nd as u64);
        }
        for j in 0..nd {
            let k = st.keys[r0 + j];
            if j == 0 {
                put_var(&mut encoded, wire_zig(k));
            } else {
                let prev = st.keys[r0 + j - 1];
                put_var(&mut encoded, (k as u64).wrapping_sub(prev as u64));
            }
            if (bflags & SIFT_PCK2_BLK_HAS_MULT) != 0 {
                put_var(&mut encoded, st.mults[r0 + j] - 1);
            }
        }
    }
    let data_off = pool.len;
    let blk = SiftPairBlockV2C {
        first_member: st.members[0],
        data_off,
        data_len: encoded.len() as u32,
        nmembers: st.nmembers,
        flags: bflags,
    };
    if !encoded.is_empty() {
        pool.append(&encoded)?;
    }
    blocks.push(blk);
    st.nmembers = 0;
    st.clear_runs();
    st.run_off[0] = 0;
    st.all_single = true;
    st.has_mult = false;
    Ok(())
}
pub(crate) fn sift_rs_f2a_pck2_write_assembled(
    out: &mut dyn ScopeOut,
    nmembers: u64,
    npairs: u64,
    any_mult: bool,
    blocks: &[SiftPairBlockV2C],
    pool: &mut SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
    let hsz = size_of::<SiftPairCkptV2HdrC>() as u64;
    let bsz = size_of::<SiftPairBlockV2C>() as u64;
    let nblocks = blocks.len() as u64;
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
    out.put(&hdr)?;
    if !blocks.is_empty() {
        out.put_all(blocks)?;
    }
    if pool.len > 0 {
        let dsec = pool.section();
        sift_f2a_scope_stream_range(out, dsec, 0, dsec.len())?;
    }
    out.pad()
}
pub(in crate::cube) fn sift_rs_f2a_pck2_write_iter(
    out: &mut dyn ScopeOut,
    it: &mut PairIter<'_>,
    mcxt: &HostMemCtx,
    pool_limit: u64,
) -> Result<(), sift_host::SiftError> {
    sift_f2a_phase_visit_pck2(2);
    let mut pool = SiftScopePoolC::default();
    pool.init(mcxt, pool_limit)?;
    let mut stage = SiftPck2StageC::default_empty();
    let mut blocks = Vec::new();
    let (mut total_members, mut total_pairs, mut any_mult, mut have_cur) = (0u64, 0u64, false, false);
    let (mut cur_member, mut cur_start) = (0i64, 0u32);
    let mut status: Result<(), sift_host::SiftError> = Ok(());
    loop {
        let run = match it.next() {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e) => {
                status = Err(e);
                break;
            }
        };
        if have_cur && run.member != cur_member {
            let nd = stage.nruns() - cur_start;
            if (stage.nmembers as usize) >= SIFT_PAIR_CKPT_V2_BLOCK as usize {
                status = Err(crate::err_of(SiftStatus::ErrInvariant, "pair checkpoint block capacity"));
                break;
            }
            stage.members[stage.nmembers as usize] = cur_member;
            stage.nmembers += 1;
            stage.run_off[stage.nmembers as usize] = stage.nruns();
            if nd != 1 || stage.mults[cur_start as usize] != 1 {
                stage.all_single = false;
            }
            total_members += 1;
            if u32::from(stage.nmembers) == SIFT_PAIR_CKPT_V2_BLOCK || stage.nruns() >= PCK2_STAGE_RUNS {
                status = crate::cube::pair_ckpt::sift_rs_f2a_pck2_stage_flush(
                    &mut stage,
                    &mut pool,
                    &mut blocks,
                    &mut any_mult,
                );
                if status.is_err() {
                    break;
                }
            }
            cur_start = stage.nruns();
        }
        if !have_cur || run.member != cur_member {
            have_cur = true;
            cur_member = run.member;
            cur_start = stage.nruns();
        }
        stage.keys.push(run.key);
        stage.mults.push(run.mult);
        if run.mult > 1 {
            stage.has_mult = true;
        }
        total_pairs += run.mult;
    }
    if status.is_ok() && have_cur {
        let nd = stage.nruns() - cur_start;
        if (stage.nmembers as usize) >= SIFT_PAIR_CKPT_V2_BLOCK as usize {
            status = Err(crate::err_of(SiftStatus::ErrInvariant, "pair checkpoint block capacity"));
        } else {
            stage.members[stage.nmembers as usize] = cur_member;
            stage.nmembers += 1;
            stage.run_off[stage.nmembers as usize] = stage.nruns();
            if nd != 1 || stage.mults[cur_start as usize] != 1 {
                stage.all_single = false;
            }
            total_members += 1;
            status = sift_rs_f2a_pck2_stage_flush(&mut stage, &mut pool, &mut blocks, &mut any_mult);
        }
    }
    pck2_finish_and_cleanup(status, out, total_members, total_pairs, any_mult, &blocks, stage, &mut pool)
}
pub(in crate::cube) fn sift_rs_f2a_pck2_write_pairs(
    out: &mut dyn ScopeOut,
    pm: &SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut handled = false;
        let st = sift_f2a_pck2_probe_write(pm, out, &mut handled);
        if !st.is_ok() || handled {
            return st;
        }
        let mut it = spm_iter_open(&*pm, None)?;
        let mcxt = sift_host_current_mcxt();
        sift_rs_f2a_pck2_write_iter(out, &mut it, sift_pg_base::pg::context(mcxt), SIFT_SCOPE_POOL_INLINE)
    }
}
pub fn sift_rs_f2a_pck2_find_block(
    s: Section<'_>,
    h: &SiftPairCkptV2HdrC,
    member: i64,
    bidx_out: &mut u64,
    mut blk_out: Option<&mut SiftPairBlockV2C>,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let hr = {
        sift_f2a_phase_visit_pck2(3);
        *found_out = false;
        h
    };
    let lo = sift_host::sort::try_partition_point_u64(0, hr.nblocks, |mid| {
        let mut b = SiftPairBlockV2C::default();
        pck2_read_block(s, hr, mid, &mut b)?;
        Ok(b.first_member <= member)
    })?;
    if lo == 0 {
        return Ok(());
    }
    *bidx_out = lo - 1;
    if let Some(blk_out) = blk_out.as_deref_mut() {
        pck2_read_block(s, hr, lo - 1, &mut *blk_out)?;
    }
    *found_out = true;
    Ok(())
}
