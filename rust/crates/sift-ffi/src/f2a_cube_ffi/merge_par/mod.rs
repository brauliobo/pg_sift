//! Live Rust replacement for `src/col/f2/cube/merge_par.c`.
//!
//! Parallel key-range scope merge planner (`sift_scope_par_merge_plan`),
//! SHM handoff pool setup (`sift_scope_par_merge_set_handoff`), worker
//! execution (`sift_scope_par_merge_worker`), and leader shard stitching
//! (`sift_scope_par_merge_finish`).

use core::ffi::{CStr, c_char, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    EmOutC, SIFT_L1_REL_OFF, SIFT_L2_CELL_REL, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_TOPK,
    SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_PAR_SHARD_L1_OFF64, SIFT_PAR_SHARD_MAGIC,
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_PAR_MERGE_MAX_ITEMS, SIFT_SCOPE_PAR_MERGE_MAX_SRC,
    SIFT_SMETA_DUAL_EXCL, SIFT_TOPK_COMPACT_GRANS, SiftEmitStreamStitchC, SiftHandoffLenC,
    SiftOptWritersC, SiftParShardFooterC, SiftScopeDayBlockEntryC, SiftScopeExclKeyC,
    SiftScopeExclMonthCellC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMergeJobC,
    SiftScopeParMergeItemC, SiftScopeParMergePlanC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeSectionC, SiftScopeWriteC, SiftScopeYearCellC, StringInfoDataC,
    sift_f2a_allocset_exact_create, sift_f2a_handoff_delete_file, sift_f2a_handoff_finish,
    sift_f2a_handoff_read, sift_f2a_handoff_read_cb, sift_f2a_handoff_reader_close,
    sift_f2a_handoff_reader_open, sift_f2a_handoff_write_cb, sift_f2a_handoff_writer_abort,
    sift_f2a_handoff_writer_init, sift_f2a_mcxt_delete_release, sift_f2a_mcxt_mem_allocated,
    sift_f2a_mcxt_reset_release, sift_f2a_mcxt_switch, sift_f2a_merge_job_await_ranges,
    sift_f2a_merge_job_range_done, sift_f2a_par_plan_next_order_add,
    sift_f2a_par_plan_next_order_init, sift_f2a_par_plan_slot_acquire,
    sift_f2a_par_plan_slot_release, sift_f2a_par_plan_spin_init, sift_f2a_par_stitch_hook,
    sift_f2a_par_stitch_members_cb, sift_f2a_par_stitch_shards_cb, sift_f2a_par_worker_budgets,
    sift_f2a_phase_visit_merge_par, sift_f2a_scope_merge_granules, sift_f2a_scope_ring_depth,
    sift_f2a_scope_write, sift_f2a_scope_write_pad,
};
use crate::f2a_cube_ffi::emit::{scope_l2_base, sift_block_end};
use crate::f2a_cube_ffi::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_abort, sift_emit_stream_opt, sift_emit_stream_set_budget,
    sift_emit_stream_share_room, sift_emit_stream_stitch_info, sift_rs_f2a_emit_stream_shard_begin,
    sift_rs_f2a_emit_stream_shard_finish, sift_rs_f2a_emit_stream_stitch_l1_desc,
    sift_rs_f2a_emit_stream_stitch_root,
};
use crate::f2a_cube_ffi::ent_month_read::{
    sift_rs_f2a_em_merge_range_budget, sift_rs_f2a_em_out_finish, sift_rs_f2a_em_out_free,
    sift_rs_f2a_em_out_init, sift_rs_f2a_em_split, sift_rs_f2a_em_stitch,
};
use crate::f2a_cube_ffi::merge::{
    scope_root_at, sift_rs_f2a_scope_merge_key_range, sift_rs_f2a_scope_merge_with,
};
use crate::f2a_cube_ffi::opt_stream::{sift_rs_f2a_opt_rebind_cube, sift_rs_f2a_opt_rebind_months};
use crate::f2a_cube_ffi::pairmap::spm_key_of_res;
use crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_append;
use crate::f2a_cube_ffi::topk::sift_rings_bytes;
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod finish;
pub(crate) mod stitch;

pub use finish::{
    sift_rs_f2a_par_stitch_members, sift_rs_f2a_par_stitch_shards,
    sift_rs_f2a_scope_par_merge_finish,
};

const SHARD_IO_BUF: usize = 64 * 1024;
const SHARD_DESC_BATCH: usize = 256;
const SHARD_ROOT_BATCH: usize = 64;
const SHARD_MIN_SLOT: u64 = 64 * 1024;

/// Stack-allocated NUL-terminated shard filename (zero heap allocation, cannot leak).
pub(super) struct ShardNameBuf {
    buf: [u8; 1024],
}

impl ShardNameBuf {
    #[inline]
    pub(super) fn as_ptr(&self) -> *const u8 {
        self.buf.as_ptr()
    }
}

fn format_shard_name(prefix: *const c_char, idx: u32) -> ShardNameBuf {
    let mut out = ShardNameBuf { buf: [0u8; 1024] };
    let p_bytes = if prefix.is_null() {
        &[][..]
    } else {
        // SAFETY: `prefix` is a NUL-terminated C string.
        unsafe { CStr::from_ptr(prefix) }.to_bytes()
    };
    let mut num_buf = [0u8; 16];
    let mut n = idx;
    let mut nlen = 0usize;
    loop {
        num_buf[nlen] = b'0' + (n % 10) as u8;
        nlen += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    num_buf[..nlen].reverse();
    let p_copy = p_bytes.len().min(1023);
    out.buf[..p_copy].copy_from_slice(&p_bytes[..p_copy]);
    let mut pos = p_copy;
    if pos < 1023 {
        out.buf[pos] = b'.';
        pos += 1;
    }
    let d_copy = nlen.min(1023 - pos);
    out.buf[pos..pos + d_copy].copy_from_slice(&num_buf[..d_copy]);
    out.buf[pos + d_copy] = 0;
    out
}

unsafe fn shard_copy_to_write(
    hr: *mut c_void,
    mut off: u64,
    mut len: u64,
    dst: *mut c_void,
    buf: &mut [u8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cap = buf.len() as u64;
    while len > 0 {
        let take = cap.min(len);
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        // SAFETY: reads shard chunk.
        crate::try_status!(unsafe {
            sift_f2a_handoff_read(hr, off, take, buf.as_mut_ptr().cast::<c_void>(), err)
        });
        // SAFETY: writes chunk to destination.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(dst, buf.as_ptr().cast::<c_void>(), take, err)
        });
        off += take;
        len -= take;
    }
    SiftStatus::Ok
}

unsafe fn key_weight(
    job: &SiftScopeMergeJobC,
    o: u32,
    cursor: &mut [u32],
    rbuf: &mut [SiftScopeL2RootC],
    w_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut key = 0i64;
    // SAFETY: reads key `o` from pairmap.
    crate::try_status!(unsafe { spm_key_of_res(&*job.pm, o, &mut key, err) });
    let mut w = 0u64;
    let mut nhave = 0u32;
    for s in 0..(job.nsrc as usize) {
        // SAFETY: `s < job.nsrc`.
        let m = unsafe { (*job.src.add(s)).meta };
        // SAFETY: `m` is valid.
        let nkeys = unsafe { (*m).hdr.nkeys };
        if cursor[s] < nkeys {
            // SAFETY: reads root `cursor[s]`.
            crate::try_status!(unsafe { scope_root_at(m, cursor[s], &mut rbuf[s], err) });
            if rbuf[s].scope_key == key {
                w += u64::from(rbuf[s].l1_count.max(1)) + u64::from(rbuf[s].nmonths);
                nhave += 1;
                cursor[s] += 1;
            }
        }
    }
    *w_out = if nhave > 1 { 4 * w } else { w };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_par_merge_plan`.
///
/// # Safety
/// `plan` and `ok_out` must be valid; `job` may be null.
pub unsafe extern "C" fn sift_rs_f2a_scope_par_merge_plan(
    job: *const SiftScopeMergeJobC,
    np: i32,
    plan: *mut SiftScopeParMergePlanC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `plan` and initializes `*ok_out`.
    let pr = unsafe {
        ptr::write_bytes(plan, 0, 1);
        *ok_out = false;
        &mut *plan
    };
    if np < 2 || job.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `job` is non-null.
    let jr = unsafe { &*job };
    if jr.pm.is_null()
        || jr.spec.is_null()
        || jr.nsrc == 0
        || (jr.nsrc as usize) > SIFT_SCOPE_PAR_MERGE_MAX_SRC
    {
        return SiftStatus::Ok;
    }
    let mut total_l0 = 0u64;
    let mut total_l1 = 0u64;
    for s in 0..(jr.nsrc as usize) {
        // SAFETY: `s < jr.nsrc`.
        let m = unsafe { &*(*jr.src.add(s)).meta };
        pr.slice_base[s] = total_l0 as u32;
        total_l0 += u64::from(m.hdr.nl0_slices);
        total_l1 += u64::from(m.hdr.nl1_nodes);
    }
    if total_l0 >= u64::from(SIFT_SCOPE_INLINE_SCAN) {
        return SiftStatus::Ok;
    }
    // SAFETY: reads `m0`, `pm->nkeys`, and total granules.
    let (m0, nkeys, total_grans) = unsafe {
        (
            &*(*jr.src).meta,
            (*jr.pm).nkeys,
            sift_f2a_scope_merge_granules(job),
        )
    };
    pr.nsrc = jr.nsrc;
    pr.nkeys = nkeys;
    pr.nrings = m0.ntopk_rings;
    pr.wide = total_grans > SIFT_TOPK_COMPACT_GRANS;
    for r in 0..pr.nrings {
        // SAFETY: computes ring depth.
        pr.depth[r as usize] = unsafe { sift_f2a_scope_ring_depth(jr.spec, nkeys, r) };
    }
    let max_items = (SIFT_SCOPE_PAR_MERGE_MAX_ITEMS as u32).min(nkeys);
    let target_items = max_items.min(12 * (np as u32));
    // SAFETY: initializes atomic `next_order`.
    unsafe { sift_f2a_par_plan_next_order_init(plan) };
    // SAFETY: splits entity-month ranges.
    crate::try_status!(unsafe {
        sift_rs_f2a_em_split(
            job.cast::<c_void>(),
            pr.em_cuts.as_mut_ptr(),
            (np as u32).min(jr.nsrc),
            &mut pr.em_ranges,
            err,
        )
    });
    if target_items < 2 || total_l1 < 64 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = pr.em_ranges > 0 };
        return SiftStatus::Ok;
    }

    let mut cursor = [0u32; SIFT_SCOPE_PAR_MERGE_MAX_SRC];
    let mut rbuf = [SiftScopeL2RootC::default(); SIFT_SCOPE_PAR_MERGE_MAX_SRC];
    let mut total_w = 0u64;
    for o in 0..nkeys {
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        let mut w = 0u64;
        // SAFETY: computes weight of key `o`.
        crate::try_status!(unsafe { key_weight(jr, o, &mut cursor, &mut rbuf, &mut w, err) });
        total_w += w;
    }
    cursor.fill(0);
    let heavy_thresh = (total_w / u64::from(2 * (np as u32))).max(1);
    let mut rem_w = total_w;
    let mut nitems = 0u32;
    let mut cur_lo = 0u32;
    let mut cur_w = 0u64;

    for o in 0..nkeys {
        let rem_slots = if nitems < target_items {
            u64::from(target_items - nitems)
        } else {
            1
        };
        let target_w = rem_w.div_ceil(rem_slots).max(1);
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        let mut w = 0u64;
        // SAFETY: computes weight of key `o`.
        crate::try_status!(unsafe { key_weight(jr, o, &mut cursor, &mut rbuf, &mut w, err) });
        rem_w = rem_w.saturating_sub(w);
        if w > heavy_thresh {
            if o > cur_lo && (nitems + 2 < max_items || (nitems + 2 == max_items && o + 1 == nkeys))
            {
                pr.items[nitems as usize] = SiftScopeParMergeItemC {
                    key_lo: cur_lo,
                    key_hi: o,
                    weight: cur_w,
                };
                nitems += 1;
                pr.items[nitems as usize] = SiftScopeParMergeItemC {
                    key_lo: o,
                    key_hi: o + 1,
                    weight: w,
                };
                nitems += 1;
                cur_lo = o + 1;
                cur_w = 0;
            } else if o == cur_lo && (nitems + 1 < max_items || o + 1 == nkeys) {
                pr.items[nitems as usize] = SiftScopeParMergeItemC {
                    key_lo: o,
                    key_hi: o + 1,
                    weight: w,
                };
                nitems += 1;
                cur_lo = o + 1;
                cur_w = 0;
            } else {
                cur_w += w;
            }
        } else if cur_w > 0 && cur_w + w > target_w && nitems + 1 < max_items {
            pr.items[nitems as usize] = SiftScopeParMergeItemC {
                key_lo: cur_lo,
                key_hi: o,
                weight: cur_w,
            };
            nitems += 1;
            cur_lo = o;
            cur_w = w;
        } else {
            cur_w += w;
            if cur_w >= target_w && o + 1 < nkeys && nitems + 1 < max_items {
                pr.items[nitems as usize] = SiftScopeParMergeItemC {
                    key_lo: cur_lo,
                    key_hi: o + 1,
                    weight: cur_w,
                };
                nitems += 1;
                cur_lo = o + 1;
                cur_w = 0;
            }
        }
    }
    if cur_lo < nkeys {
        pr.items[nitems as usize] = SiftScopeParMergeItemC {
            key_lo: cur_lo,
            key_hi: nkeys,
            weight: cur_w,
        };
        nitems += 1;
    }
    let mut active_items = 0u32;
    for i in 0..(nitems as usize) {
        if pr.items[i].weight > 0 {
            active_items += 1;
        }
    }
    if active_items < 2 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = pr.em_ranges > 0 };
        return SiftStatus::Ok;
    }
    pr.nitems = nitems;
    pr.active_items = active_items;
    let mut ord: Vec<u32> = (0..nitems).collect();
    ord.sort_unstable_by(|&ia, &ib| {
        pr.items[ib as usize]
            .weight
            .cmp(&pr.items[ia as usize].weight)
            .then_with(|| ia.cmp(&ib))
    });
    for (i, &v) in ord.iter().enumerate() {
        pr.order[i] = v;
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

/// C-ABI export for `sift_scope_par_merge_set_handoff`.
///
/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_par_merge_set_handoff(
    plan: *mut SiftScopeParMergePlanC,
    shm_cap: u64,
) {
    // SAFETY: `plan` is valid.
    let pr = unsafe { &mut *plan };
    let max_shards = (SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + SIFT_SCOPE_PAR_MERGE_MAX_SRC) as u32;
    let total_shards = pr.active_items + pr.em_ranges;
    pr.pool_nslots = 0;
    pr.pool_next = 0;
    pr.pool_free_n = 0;
    pr.pool_slot_cap = 0;
    if total_shards == 0 || shm_cap < 4096 {
        return;
    }
    let mut nslots = u64::from(total_shards).min((shm_cap / SHARD_MIN_SLOT).max(1)) as u32;
    if nslots > max_shards {
        nslots = max_shards;
    }
    pr.pool_slot_cap = (shm_cap / u64::from(nslots)) & !7u64;
    if pr.pool_slot_cap == 0 {
        return;
    }
    // SAFETY: initializes PG spinlock.
    unsafe { sift_f2a_par_plan_spin_init(plan) };
    pr.pool_nslots = nslots;
}

unsafe fn merge_members(
    job: &SiftScopeMergeJobC,
    plan: &SiftScopeParMergePlanC,
    range: u32,
    wr: *mut SiftScopeWriteC,
    pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_merge_par(0) };
    let mut secs = Vec::with_capacity(job.nsrc as usize);
    for s in 0..(job.nsrc as usize) {
        // SAFETY: `s < job.nsrc`.
        secs.push(unsafe { (*(*job.src.add(s)).meta).entity_month });
    }
    let lo = if range == 0 {
        ptr::null()
    } else {
        ptr::from_ref(&plan.em_cuts[range as usize])
    };
    let hi = if range + 1 == plan.em_ranges {
        ptr::null()
    } else {
        ptr::from_ref(&plan.em_cuts[(range + 1) as usize])
    };
    // SAFETY: runs budgeted entity-month range merge.
    unsafe {
        sift_rs_f2a_em_merge_range_budget(
            secs.as_ptr(),
            job.nsrc,
            lo,
            hi,
            wr.cast::<c_void>(),
            pool_limit,
            budget,
            err,
        )
    }
}

/// FFI entrypoint for `sift_scope_par_merge_worker`.
///
/// # Safety
/// `job`, `plan`, `fs`, and `prefix` must be valid; `shm` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_par_merge_worker(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: borrows `job`, `plan`, `m0`.
    let (jr, pr, m0) = unsafe { (&*job, &mut *plan, &*(*(*job).src).meta) };
    let has_time = m0.hdr.time_leaf >= 0;
    let has_excl = (m0.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    let mut part_budget = 0usize;
    let mut shard_lim = 0u64;
    let mut spec_pb: *mut SiftScopePoolBudgetC = ptr::null_mut();
    // SAFETY: reads worker budgets from spec.
    unsafe { sift_f2a_par_worker_budgets(job, &mut part_budget, &mut shard_lim, &mut spec_pb) };

    // SAFETY: gets current context and creates worker allocset.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let mut wcx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates worker allocset.
    crate::try_status!(unsafe {
        sift_f2a_allocset_exact_create(cur_cx, c"scope par merge worker".as_ptr(), &mut wcx, err)
    });
    let mut local_budget = crate::f2a_cube_ffi::new_pool_budget(part_budget, wcx);
    let pb = if !spec_pb.is_null() {
        spec_pb
    } else {
        &mut local_budget
    };
    // SAFETY: gets handoff write callback pointer.
    let hw_cb = unsafe { sift_f2a_handoff_write_cb() };

    let mut status = SiftStatus::Ok;
    loop {
        // SAFETY: atomically claims next work item.
        let ord = unsafe { sift_f2a_par_plan_next_order_add(plan) };
        if ord >= pr.nitems + pr.em_ranges {
            break;
        }
        // SAFETY: checks interrupts.
        status = unsafe { sift_host_check_interrupts(err) };
        if !status.is_ok() {
            break;
        }
        let idx = if ord < pr.nitems {
            pr.order[ord as usize]
        } else {
            ord
        };
        let is_key_item = idx < pr.nitems;
        if is_key_item && pr.items[idx as usize].weight == 0 {
            pr.shard_len[idx as usize] = SiftHandoffLenC::default();
            pr.shard_slot[idx as usize] = 0;
            continue;
        }
        // SAFETY: switches into `wcx`.
        let old = unsafe { sift_f2a_mcxt_switch(wcx) };
        let name = format_shard_name(prefix, idx);
        let mut slot = if !shm.is_null() && pr.pool_nslots > 0 {
            // SAFETY: acquires SHM handoff slot.
            unsafe { sift_f2a_par_plan_slot_acquire(plan) }
        } else {
            -1
        };
        let mut hw = [0u64; 182];
        let mut st_ptr: *mut SiftEmitStreamState = ptr::null_mut();

        let (slot_shm, slot_cap) = if slot >= 0 {
            // SAFETY: computes slot offset inside `shm`.
            (
                unsafe { shm.add((slot as usize) * (pr.pool_slot_cap as usize)) },
                pr.pool_slot_cap,
            )
        } else {
            (ptr::null_mut(), 0)
        };
        // SAFETY: initializes handoff writer.
        let mut item_st = unsafe {
            sift_f2a_handoff_writer_init(
                hw.as_mut_ptr().cast::<c_void>(),
                slot_shm,
                slot_cap,
                fs,
                name.as_ptr().cast::<c_char>(),
                wcx,
                err,
            )
        };
        if item_st.is_ok() {
            let mut wr =
                crate::f2a_cube_ffi::writer_with_append(hw_cb, hw.as_mut_ptr().cast::<c_void>(), 0);
            if !is_key_item {
                // SAFETY: runs entity-month range merge into `wr`.
                item_st =
                    unsafe { merge_members(jr, pr, idx - pr.nitems, &mut wr, shard_lim, pb, err) };
            } else {
                let it = pr.items[idx as usize];
                // SAFETY: begins shard emit stream.
                item_st = unsafe {
                    sift_rs_f2a_emit_stream_shard_begin(
                        &mut wr,
                        pr.wide,
                        pr.nrings,
                        has_time,
                        has_excl,
                        shard_lim,
                        &mut st_ptr,
                        err,
                    )
                };
                if item_st.is_ok() {
                    // SAFETY: sets budgets and runs key-range merge.
                    unsafe {
                        sift_emit_stream_set_budget(st_ptr, pb);
                        sift_emit_stream_share_room(st_ptr, part_budget as u64);
                    }
                    // SAFETY: streams key range `[key_lo, key_hi)` into shard.
                    item_st = unsafe {
                        sift_rs_f2a_scope_merge_key_range(
                            job,
                            pr.slice_base.as_ptr(),
                            pr.depth.as_ptr(),
                            pr.nrings,
                            pr.wide,
                            it.key_lo,
                            it.key_hi,
                            st_ptr,
                            wcx,
                            err,
                        )
                    };
                }
                if item_st.is_ok() {
                    let mut ft = SiftParShardFooterC::default();
                    // SAFETY: finishes shard stream.
                    item_st = unsafe {
                        sift_rs_f2a_emit_stream_shard_finish(st_ptr, &mut wr, &mut ft, err)
                    };
                    if item_st.is_ok() {
                        st_ptr = ptr::null_mut();
                    }
                }
            }
            if item_st.is_ok() {
                let mut hlen = SiftHandoffLenC::default();
                // SAFETY: finishes handoff writer.
                item_st = unsafe {
                    sift_f2a_handoff_finish(hw.as_mut_ptr().cast::<c_void>(), &mut hlen, err)
                };
                if item_st.is_ok() {
                    if slot >= 0 && hlen.shm_len == 0 {
                        // SAFETY: releases unused SHM slot.
                        unsafe { sift_f2a_par_plan_slot_release(plan, slot) };
                        slot = -1;
                    }
                    pr.shard_slot[idx as usize] = if slot >= 0 { (slot + 1) as u16 } else { 0 };
                    pr.shard_len[idx as usize] = hlen;
                    slot = -1;
                }
            }
        }
        if !item_st.is_ok() {
            // SAFETY: aborts shard stream, unwind-closes handoff file, releases SHM slot.
            unsafe {
                sift_emit_stream_abort(st_ptr);
                sift_f2a_handoff_writer_abort(hw.as_mut_ptr().cast::<c_void>());
                if slot >= 0 {
                    sift_f2a_par_plan_slot_release(plan, slot);
                }
                sift_f2a_mcxt_switch(old);
            }
            status = item_st;
            break;
        }
        // SAFETY: restores context and resets `wcx`.
        unsafe {
            sift_f2a_mcxt_switch(old);
            sift_f2a_mcxt_reset_release(wcx);
        }
        if is_key_item && !jr.range_done.is_null() {
            // SAFETY: invokes `job->range_done()`.
            status = unsafe { sift_f2a_merge_job_range_done(job, err) };
            if !status.is_ok() {
                break;
            }
        }
    }

    // SAFETY: deletes `wcx`.
    unsafe { sift_f2a_mcxt_delete_release(wcx) };
    status
}
