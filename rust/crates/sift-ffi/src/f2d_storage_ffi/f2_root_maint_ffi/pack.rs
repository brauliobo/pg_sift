//! Format 2 small-part packing and tail rehoming of packed pages
//! (replaces `src/host_pg/f2_root_pg_pack.c`).

use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::f2_root::pack_plan::{
    PackSlotGroup, PackSwapMatch, SIFT_PACKED_MAX_SLOTS, filter_pack_candidates, group_pack_slots,
    match_swap_candidates, plan_next_pack_batch, summarize_pack_bins,
};
use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::journal_pack_ffi::sift_rs_pack_assign_bins;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    CTail, SIFT_PART_FLAG_PACKED_SLOT, sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_tail_fsm_action_try, sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current,
    sift_f2s3_tail_mf_leaf_from_try,
};
use crate::f2d_storage_ffi::pg_prims::{
    sift_f2_pg_horizon_vac_begin_try, sift_f2_pg_vac_delay_point_try,
};
use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset, pg_rs_call, pg_rs_call_out};

const SIFT_PACKED_MIN_BATCH: usize = 2;
const SIFT_COMPAT_PACK_OWNERS: u64 = 1u64 << 23;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PackCand {
    pub(super) part_id: u64,
    pub(super) key_lo: [u8; 40],
    pub(super) d: CSiftPartDesc,
    pub(super) len: u16,
    pub(super) from: u32,
    pub(super) bin: i32,
}

#[derive(Copy, Clone, Debug)]
struct PackBin {
    used: u32,
    n: usize,
}

use super::prims::{
    sift_f2s3_pack_commit_batch_try, sift_f2s3_pack_due_try, sift_f2s3_pack_item_len_try,
    sift_f2s3_pack_meta_compat_try, sift_f2s3_pack_read_packable_try,
    sift_f2s3_pack_rehome_tail_commit_try, sift_f2s3_pack_stage_pace_try,
    sift_f2s3_pack_step_budget, sift_f2s3_pack_step_spent, sift_f2s3_pack_visit,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct PackGroupC {
    pub(super) part_id: u64,
    pub(super) slots: [c_int; SIFT_PACKED_MAX_SLOTS],
    pub(super) n: c_int,
}

/// Rust-side swap candidate matching invoked from C `sift_f2s3_pack_commit_batch_try`.
///
/// # Safety
/// Pointers cover their respective counts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_pack_match_swap_rs(
    c: *const PackCand,
    slots: *const c_int,
    n: c_int,
    parts: *const CSiftPartDesc,
    np: c_int,
    out_slot_idx: *mut c_int,
    out_live_idx: *mut c_int,
    out_rel_blk: *mut u32,
) -> c_int {
    let nu = usize::try_from(n).unwrap_or(0).min(SIFT_PACKED_MAX_SLOTS);
    let npu = usize::try_from(np).unwrap_or(0);
    let sl = unsafe { opt_slice(slots, nu) };
    let pts = unsafe { opt_slice(parts, npu) };
    let mut cg = [0u64; SIFT_PACKED_MAX_SLOTS];
    let mut cb = [0u32; SIFT_PACKED_MAX_SLOTS];
    let mut cf = [0u32; SIFT_PACKED_MAX_SLOTS];
    let mut si = [0i32; SIFT_PACKED_MAX_SLOTS];
    for k in 0..nu {
        let cand = unsafe { &*c.add(sl[k] as usize) };
        cg[k] = cand.d.part_gen;
        cb[k] = cand.d.header_blk;
        cf[k] = cand.from;
        si[k] = k as i32;
    }
    let lg: Vec<u64> = pts.iter().map(|p| p.part_gen).collect();
    let lb: Vec<u32> = pts.iter().map(|p| p.header_blk).collect();
    let mut matched = [PackSwapMatch::default(); SIFT_PACKED_MAX_SLOTS];
    let nm = match_swap_candidates(
        &cg[..nu],
        &cb[..nu],
        &cf[..nu],
        &si[..nu],
        &lg,
        &lb,
        &mut matched,
    );
    for (m, item) in matched.iter().take(nm).enumerate() {
        unsafe {
            *out_slot_idx.add(m) = sl[item.slot_idx as usize];
            *out_live_idx.add(m) = item.live_part_idx;
            *out_rel_blk.add(m) = item.release_blk;
        }
    }
    nm as c_int
}

unsafe fn survey_part(
    rel: *mut c_void,
    e: &CSiftPartitionEntry,
    d: &CSiftPartDesc,
    cands: &mut Vec<PackCand>,
) -> Result<(), SiftError> {
    let mut len = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_pack_item_len_try(rel, d, e.part_id as u32, &mut len, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if len == 0 {
        return Ok(());
    }
    let packed = (u32::from(d.flags) & SIFT_PART_FLAG_PACKED_SLOT) != 0;
    cands.push(PackCand {
        part_id: e.part_id,
        key_lo: e.key_lo,
        d: *d,
        len: len as u16,
        from: if packed {
            d.header_blk
        } else {
            INVALID_BLOCK_NUMBER
        },
        bin: 0,
    });
    Ok(())
}

unsafe fn survey(rel: *mut c_void) -> Result<Vec<PackCand>, SiftError> {
    let mut ents = ptr::null_mut();
    let mut nents: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    check_eb(
        unsafe { sift_f2s3_pack_read_packable_try(rel, &mut ents, &mut nents, &mut eb) },
        &eb,
    )?;
    let mut cands = Vec::with_capacity(64);
    let res = unsafe {
        super::walk_entry_parts(rel, ents, nents, c"sift pack survey", |e, d| {
            survey_part(rel, e, d, &mut cands)
        })
    };
    unsafe { sift_host_free(ents.cast()) };
    res?;
    if cands.is_empty() {
        return Ok(cands);
    }
    let from_blks: Vec<u32> = cands.iter().map(|c| c.from).collect();
    let lens: Vec<u16> = cands.iter().map(|c| c.len).collect();
    let mut keep_idx = vec![0i32; cands.len()];
    let keep = filter_pack_candidates(&from_blks, &lens, SIFT_PAGE_PAYLOAD as u32, &mut keep_idx);
    let filtered = keep_idx[..keep]
        .iter()
        .map(|&idx| cands[idx as usize])
        .collect();
    Ok(filtered)
}

fn assign_bins(cands: &mut [PackCand]) -> Vec<PackBin> {
    let n = cands.len();
    if n == 0 {
        return Vec::new();
    }
    cands.sort_by(|a, b| b.len.cmp(&a.len));
    let lens: Vec<u16> = cands.iter().map(|c| c.len).collect();
    let mut assigned = vec![0i32; n];
    let nbins = unsafe { sift_rs_pack_assign_bins(lens.as_ptr(), n as i32, assigned.as_mut_ptr()) };
    let nb = usize::try_from(nbins).unwrap_or(0);
    let mut used = vec![0u32; nb.max(1)];
    let mut counts = vec![0i32; nb.max(1)];
    summarize_pack_bins(&lens, &assigned, nb, &mut used[..nb], &mut counts[..nb]);
    for (c, &b) in cands.iter_mut().zip(assigned.iter()) {
        c.bin = b;
    }
    cands.sort_by(|a, b| match a.bin.cmp(&b.bin) {
        Ordering::Equal => b.len.cmp(&a.len),
        other => other,
    });
    (0..nb)
        .map(|b| PackBin {
            used: used[b],
            n: counts[b].max(0) as usize,
        })
        .collect()
}

unsafe fn pack_bins(rel: *mut c_void, c: &[PackCand]) -> Result<c_int, SiftError> {
    unsafe { sift_f2s3_pack_visit(1) };
    let n = c.len().min(SIFT_PACKED_MAX_SLOTS);
    let mut pids = [0u64; SIFT_PACKED_MAX_SLOTS];
    for i in 0..n {
        pids[i] = c[i].part_id;
    }
    let mut raw = [PackSlotGroup::default(); SIFT_PACKED_MAX_SLOTS];
    let ng = group_pack_slots(&pids[..n], &mut raw);
    let mut groups = [PackGroupC {
        part_id: 0,
        slots: [0; SIFT_PACKED_MAX_SLOTS],
        n: 0,
    }; SIFT_PACKED_MAX_SLOTS];
    for g in 0..ng {
        groups[g].part_id = raw[g].part_id;
        groups[g].slots = raw[g].slots;
        groups[g].n = raw[g].n as c_int;
    }
    let mut swapped: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_pack_commit_batch_try(
            rel,
            c.as_ptr(),
            n as c_int,
            groups.as_ptr(),
            ng as c_int,
            &mut swapped,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(swapped)
}

unsafe fn pack_batch(
    rel: *mut c_void,
    cands: &[PackCand],
    bins: &[PackBin],
) -> Result<c_int, SiftError> {
    unsafe { sift_f2s3_pack_visit(0) };
    let caller = unsafe { sift_f2s3_tail_mcxt_current() };
    let mut tmp = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_chk_mcxt_create_try(c"sift pack bin".as_ptr(), &mut tmp, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let budget = unsafe { sift_f2s3_pack_step_budget() };
    let from_blks: Vec<u32> = cands.iter().map(|c| c.from).collect();
    let bin_counts: Vec<i32> = bins.iter().map(|b| b.n as i32).collect();
    let mut packed: c_int = 0;
    let res = (|| -> Result<(), SiftError> {
        let mut b = 0usize;
        let mut at = 0usize;
        while b < bins.len() && !unsafe { sift_f2s3_pack_step_spent(budget) } {
            let first = b;
            let (bins_used, n) = plan_next_pack_batch(&from_blks, &bin_counts, b, at);
            b += bins_used;
            if n > 0 {
                let st = unsafe {
                    sift_f2s3_pack_stage_pace_try(
                        first as c_int,
                        bins.len() as c_int,
                        false,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                let prev = unsafe { sift_f2s3_chk_mcxt_switch(tmp) };
                let r = unsafe { pack_bins(rel, &cands[at..at + n]) };
                unsafe { sift_f2s3_chk_mcxt_switch(prev) };
                unsafe { pg_mcxt_reset(tmp) };
                packed += r?;
                at += n;
                let st = unsafe { sift_f2_pg_vac_delay_point_try(&mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                let st = unsafe {
                    sift_f2s3_pack_stage_pace_try(
                        first as c_int,
                        bins.len() as c_int,
                        true,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            } else {
                at += bins[b].n;
                b += 1;
            }
        }
        Ok(())
    })();
    unsafe { sift_f2s3_chk_mcxt_switch(caller) };
    unsafe { pg_mcxt_delete(tmp) };
    res?;
    Ok(packed)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_pack_tails(rel: *mut c_void) -> c_int {
    unsafe {
        pg_rs_call_out(rel, 0, |out, eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2_pg_horizon_vac_begin_try(rel, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let res = (|| -> Result<c_int, SiftError> {
                    let mut due = false;
                    let st = sift_f2s3_pack_due_try(rel, &mut due, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    if !due {
                        return Ok(0);
                    }
                    let mut cands = survey(rel)?;
                    if cands.len() < SIFT_PACKED_MIN_BATCH {
                        return Ok(0);
                    }
                    let bins = assign_bins(&mut cands);
                    let _ = bins.first().map(|b| b.used);
                    pack_batch(rel, &cands, &bins)
                })();
                sift_horizon_vacuum_read_end(rel);
                *out = res?;
                Ok(())
            })
        })
    }
}

unsafe fn sample_tail_peak(t: &CTail) {
    if !t.resume.is_null() {
        let bytes = unsafe { sift_f2s3_tail_mcxt_bytes(t.cx, true) };
        let r = unsafe { &mut *t.resume };
        if bytes > r.peak {
            r.peak = bytes;
        }
    }
}

pub(crate) unsafe fn rehome_packed_try(
    rel: *mut c_void,
    from: u32,
    t: *const CTail,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(eb, || {
            let mut compat = 0u64;
            let mut ceb = SiftErrBuf::zeroed();
            let st = sift_f2s3_pack_meta_compat_try(rel, &mut compat, &mut ceb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &ceb));
            }
            if (compat & SIFT_COMPAT_PACK_OWNERS) == 0 {
                return Ok(());
            }
            let tr = &*t;
            let caller = sift_f2s3_tail_mcxt_current();
            let mut scratch = ptr::null_mut();
            check_eb(
                sift_f2s3_chk_mcxt_create_try(
                    c"sift packed rehome bin".as_ptr(),
                    &mut scratch,
                    &mut ceb,
                ),
                &ceb,
            )?;
            let res = (|| -> Result<(), SiftError> {
                let mut cands = Vec::with_capacity(64);
                let nl = usize::try_from(tr.nlists).unwrap_or(0);
                for i in 0..nl {
                    let lst = &*tr.lists.add(i);
                    let np = usize::try_from(lst.nparts).unwrap_or(0);
                    for p in 0..np {
                        let d = &*lst.parts.add(p);
                        if (u32::from(d.flags) & SIFT_PART_FLAG_PACKED_SLOT) == 0
                            || d.header_blk < from
                        {
                            continue;
                        }
                        let prev = sift_f2s3_chk_mcxt_switch(scratch);
                        let r = survey_part(rel, &lst.entry, d, &mut cands);
                        sample_tail_peak(tr);
                        sift_f2s3_chk_mcxt_switch(prev);
                        pg_mcxt_reset(scratch);
                        r?;
                    }
                }
                let bins = assign_bins(&mut cands);
                let mut at = 0usize;
                for bin in &bins {
                    let prev = sift_f2s3_chk_mcxt_switch(scratch);
                    let r = pack_bins(rel, &cands[at..at + bin.n]);
                    let swapped = match r {
                        Ok(s) => s,
                        Err(e) => {
                            sift_f2s3_chk_mcxt_switch(prev);
                            return Err(e);
                        }
                    };
                    if swapped > 0 {
                        let mut u = 0u64;
                        let st = sift_f2s3_tail_fsm_action_try(
                            rel,
                            3,
                            0,
                            0,
                            &mut u,
                            ptr::null_mut(),
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            sift_f2s3_chk_mcxt_switch(prev);
                            return Err(err_from_buf(st, &ceb));
                        }
                    }
                    sample_tail_peak(tr);
                    sift_f2s3_chk_mcxt_switch(prev);
                    pg_mcxt_reset(scratch);
                    at += bin.n;
                }
                if !bins.is_empty() && !tr.resume.is_null() && (*tr.resume).directory_done && nl > 0
                {
                    let mut meta_used = 0u64;
                    let st = sift_f2s3_tail_fsm_action_try(
                        rel,
                        7,
                        u64::from(from),
                        0,
                        &mut meta_used,
                        ptr::null_mut(),
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    if meta_used != 0 {
                        let e = &(*tr.lists.add(nl - 1)).entry;
                        let mut mr = core::mem::zeroed();
                        let mut path_hi = 0u32;
                        let st = sift_f2s3_tail_mf_leaf_from_try(
                            rel,
                            e.key_lo.as_ptr(),
                            &mut mr,
                            &mut path_hi,
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        if !mr.entries.is_null() {
                            sift_host_free(mr.entries.cast());
                        }
                        if path_hi >= from {
                            let st = sift_f2s3_pack_rehome_tail_commit_try(rel, e, &mut ceb);
                            if st != SiftStatus::Ok {
                                return Err(err_from_buf(st, &ceb));
                            }
                        }
                    }
                }
                Ok(())
            })();
            sift_f2s3_chk_mcxt_switch(caller);
            pg_mcxt_delete(scratch);
            res
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_rehome_packed(rel: *mut c_void, from: u32, t: *const CTail) {
    unsafe {
        pg_rs_call(rel, |eb| rehome_packed_try(rel, from, t, eb));
    }
}
