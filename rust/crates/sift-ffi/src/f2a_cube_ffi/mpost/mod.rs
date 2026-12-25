//! Live Rust replacement for `src/col/f2/cube/mpost.c`.
//!
//! Partition-local physical member postings writer (`SEC_SCOPE_MEMBER_POSTINGS`, 0x0420).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_MPOST_BLOCK, SIFT_MPOST_HDR_RDEP, SIFT_MPOST_MAGIC, SIFT_MPOST_PART_BITMAP,
    SIFT_MPOST_PART_COARSE, SIFT_MPOST_V2_MAGIC, SIFT_MPOST_V2_VER, SIFT_MPOST_VER, SiftEntHomeC,
    SiftHomeSetC, SiftMemberPostBlockC, SiftMemberPostHdrC, SiftMemberPostPartC, SiftMpostAccC,
    SiftMpostCoarseC, SiftMpostLayoutC, SiftMpostRecC, SiftMpostSpanC, SiftMpostWriterC,
    SiftScopeGranHeadC, SiftScopePartMapEntryC, SiftScopePoolBudgetC, SiftScopeSectionC,
    sift_f2a_gran_source_runs_opt, sift_f2a_mpost_build_rdep, sift_f2a_mpost_close_files,
    sift_f2a_mpost_collect_source_parts, sift_f2a_mpost_write_v2, sift_f2a_phase_visit_mpost,
    sift_f2a_scope_inline_pool_cap, sift_f2a_scpool_append, sift_f2a_scpool_append_section,
    sift_f2a_scpool_attach_budget, sift_f2a_scpool_close, sift_f2a_scpool_init,
    sift_f2a_scpool_len, sift_f2a_scpool_meta, sift_f2a_scpool_section, sift_f2a_scpool_set_len,
    sift_f2a_scsort_cap, sift_f2a_scsort_close, sift_f2a_scsort_finish, sift_f2a_scsort_init_mpost,
    sift_f2a_scsort_len, sift_f2a_scsort_put,
};
use crate::f2a_cube_ffi::part_contrib::sift_u64_sort_dedup;
use crate::f2a_cube_ffi::wire::{WireCurC, put_var};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod serialize;

pub(crate) use serialize::collect_pids_vec;
pub use serialize::{
    sift_f2a_mpost_skip_gran_list, sift_rs_f2a_mpost_finish, sift_rs_f2a_mpost_finish_source,
    sift_rs_f2a_mpost_finish_ver, sift_rs_f2a_mpost_mw_close, sift_rs_f2a_mpost_mw_serialize,
};

const SIFT_SCOPE_POOL_INLINE: u64 = 16 * 1024 * 1024;

#[inline]
const fn mpost_part_budget(ng: u32) -> u64 {
    let raw = (ng as u64) * 512;
    let lo = if raw > 65536 { raw } else { 65536 };
    let cap = 16u64 << 20;
    if lo < cap { lo } else { cap }
}

/// Comparator for `SiftMpostRecC` used by `SiftScopeSort`.
///
/// # Safety
/// `a` and `b` must point to valid `SiftMpostRecC`.
pub unsafe extern "C" fn sift_f2a_mpost_rec_cmp(a: *const c_void, b: *const c_void) -> i32 {
    // SAFETY: valid pointers.
    let (x, y) = unsafe { (&*a.cast::<SiftMpostRecC>(), &*b.cast::<SiftMpostRecC>()) };
    crate::f2a_cube_ffi::ord_i32(
        x.part_id
            .cmp(&y.part_id)
            .then_with(|| x.member.cmp(&y.member))
            .then_with(|| x.gidx.cmp(&y.gidx)),
    )
}

/// FFI entrypoint for `sift_mpost_init`.
///
/// # Safety
/// `a` and `mcxt` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_init(
    a: *mut SiftMpostAccC,
    mcxt: *mut HostMemCtx,
    budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries inline pool cap.
    let inline_cap = unsafe { sift_f2a_scope_inline_pool_cap(SIFT_SCOPE_POOL_INLINE) };
    let rsz = size_of::<SiftMpostRecC>() as u64;
    let mut lim = 65536u64.min(inline_cap / (2 * rsz));
    // SAFETY: zeroes `a`.
    let ar = unsafe {
        ptr::write_bytes(a, 0, 1);
        &mut *a
    };
    ar.active = true;
    ar.mcxt = mcxt;
    ar.budget = budget;
    if !budget.is_null() {
        // SAFETY: `budget` is non-null.
        let blim = unsafe { (*budget).limit };
        if blim > 0 {
            lim = lim.min(blim / (4 * rsz));
        }
    }
    // SAFETY: initializes embedded `SiftScopeSort`.
    crate::try_status!(unsafe {
        sift_f2a_scsort_init_mpost(
            ar.recs.as_mut_ptr().cast::<c_void>(),
            mcxt,
            budget.cast::<c_void>(),
            size_of::<SiftMpostRecC>(),
            err,
        )
    });
    // SAFETY: reads sort capacity.
    let cap = unsafe { sift_f2a_scsort_cap(ar.recs.as_ptr().cast::<c_void>()) };
    ar.rec_limit = lim.min(cap);
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_mpost_close`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_close(
    a: *mut SiftMpostAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    if !ar.active {
        return SiftStatus::Ok;
    }
    // SAFETY: closes sort.
    let st = unsafe { sift_f2a_scsort_close(ar.recs.as_mut_ptr().cast::<c_void>(), err) };
    // SAFETY: frees coarse array and zeroes `a`.
    unsafe {
        pfree(ar.coarse.cast::<c_void>());
        ptr::write_bytes(a, 0, 1);
    }
    st
}

/// C-ABI export for `sift_mpost_close_files`.
///
/// # Safety
/// `a` and `close_file` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_close_files(a: *mut SiftMpostAccC, close_file: *const c_void) {
    // SAFETY: `a` is valid.
    if unsafe { (*a).active } {
        // SAFETY: closes embedded sort BufFiles.
        unsafe { sift_f2a_mpost_close_files(a, close_file) };
    }
}

/// FFI entrypoint for `sift_mpost_note`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_note(
    a: *mut SiftMpostAccC,
    part_id: u64,
    member: i64,
    gidx: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    if !ar.active {
        return SiftStatus::Ok;
    }
    let rec = SiftMpostRecC {
        part_id,
        member,
        gidx,
        pad: 0,
    };
    // SAFETY: puts record into sort.
    unsafe {
        sift_f2a_scsort_put(
            ar.recs.as_mut_ptr().cast::<c_void>(),
            ptr::from_ref(&rec).cast::<c_void>(),
            err,
        )
    }
}

/// C-ABI export for `sift_mpost_note_coarse`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_mpost_note_coarse(
    a: *mut SiftMpostAccC,
    part_id: u64,
    lo: i64,
    hi: i64,
) {
    // SAFETY: records phase visit and borrows `a`.
    let ar = unsafe {
        sift_f2a_phase_visit_mpost(0);
        &mut *a
    };
    if !ar.active {
        return;
    }
    for i in 0..(ar.ncoarse as usize) {
        // SAFETY: `i < ar.ncoarse`.
        let ci = unsafe { &mut *ar.coarse.add(i) };
        if ci.part_id == part_id {
            ci.member_lo = ci.member_lo.min(lo);
            ci.member_hi = ci.member_hi.max(hi);
            return;
        }
    }
    // SAFETY: appends coarse entry to `ar.coarse` in `ar.mcxt`.
    unsafe {
        crate::f2a_cube_ffi::pg_vec_push_in(
            ar.mcxt,
            &mut ar.coarse,
            &mut ar.ncoarse,
            &mut ar.ccap,
            16,
            SiftMpostCoarseC {
                part_id,
                member_lo: lo,
                member_hi: hi,
            },
        );
    }
}

unsafe fn find_coarse(a: &SiftMpostAccC, part_id: u64) -> Option<SiftMpostCoarseC> {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost(4) };
    for i in 0..(a.ncoarse as usize) {
        // SAFETY: `i < a.ncoarse`.
        let c = unsafe { *a.coarse.add(i) };
        if c.part_id == part_id {
            return Some(c);
        }
    }
    None
}

unsafe fn mpost_can_fit(a: &SiftMpostAccC, extra: u32) -> bool {
    // SAFETY: reads sort record count.
    let rn = unsafe { sift_f2a_scsort_len(a.recs.as_ptr().cast::<c_void>()) };
    if rn + u64::from(extra) > a.rec_limit {
        return false;
    }
    if !a.budget.is_null() {
        // SAFETY: `a.budget` is non-null.
        let b = unsafe { &*a.budget };
        if b.limit > 0
            && b.used + u64::from(extra) * (size_of::<SiftMpostRecC>() as u64) > b.limit / 2
        {
            return false;
        }
    }
    true
}

unsafe fn mpost_degrade_granule(a: *mut SiftMpostAccC, part_id: u64, h: &SiftScopeGranHeadC) {
    if h.member.has_min_max {
        // SAFETY: notes coarse range.
        unsafe { sift_mpost_note_coarse(a, part_id, h.member.min, h.member.max) };
    } else {
        // SAFETY: notes unbounded coarse range.
        unsafe { sift_mpost_note_coarse(a, part_id, i64::MIN, i64::MAX) };
    }
}

unsafe fn mpost_begin_granule(
    a: *mut SiftMpostAccC,
    part_id: u64,
    h: &SiftScopeGranHeadC,
    has_rows: bool,
) -> bool {
    // SAFETY: records phase visit and borrows `a`.
    let ar = unsafe {
        sift_f2a_phase_visit_mpost(1);
        &*a
    };
    if !ar.active || !has_rows {
        return false;
    }
    // SAFETY: checks budget and coarse table.
    if !unsafe { mpost_can_fit(ar, 1) } || unsafe { find_coarse(ar, part_id) }.is_some() {
        // SAFETY: degrades partition to coarse fence.
        unsafe { mpost_degrade_granule(a, part_id, h) };
        return false;
    }
    true
}

/// FFI entrypoint for `sift_mpost_note_granule`.
///
/// # Safety
/// `a` and `h` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_mpost_note_granule(
    a: *mut SiftMpostAccC,
    part_id: u64,
    gidx: u32,
    h: *const SiftScopeGranHeadC,
    src: *const c_void,
    homes: *const SiftHomeSetC,
    caller: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `h` is valid.
    let hr = unsafe { &*h };
    // SAFETY: checks eligibility.
    if !unsafe { mpost_begin_granule(a, part_id, hr, hr.nrows > 0 && hr.member.nnull != hr.nrows) }
    {
        return SiftStatus::Ok;
    }
    if hr.member.has_min_max && hr.member.nnull == 0 && hr.member.min == hr.member.max {
        // SAFETY: notes single member.
        return unsafe { sift_rs_f2a_mpost_note(a, part_id, hr.member.min, gidx, err) };
    }
    if !homes.is_null() {
        // SAFETY: `homes` is non-null.
        let hsr = unsafe { &*homes };
        if hsr.nruns > 0 {
            // SAFETY: checks budget fit.
            if !unsafe { mpost_can_fit(&*a, hsr.nruns) } {
                // SAFETY: degrades to coarse.
                unsafe { mpost_degrade_granule(a, part_id, hr) };
                return SiftStatus::Ok;
            }
            for i in 0..(hsr.nruns as usize) {
                // SAFETY: `i < hsr.nruns`.
                let ent = unsafe { (*hsr.runs.add(i)).entity_id };
                // SAFETY: notes entity.
                crate::try_status!(unsafe { sift_rs_f2a_mpost_note(a, part_id, ent, gidx, err) });
            }
            return SiftStatus::Ok;
        }
    }
    if !src.is_null() {
        let mut runs = vec![SiftEntHomeC::default(); hr.nrows as usize];
        let mut has_cb = false;
        let mut nruns = 0u32;
        // SAFETY: calls `src->runs` if non-null.
        crate::try_status!(unsafe {
            sift_f2a_gran_source_runs_opt(
                src,
                gidx,
                runs.as_mut_ptr(),
                caller,
                &mut has_cb,
                &mut nruns,
                err,
            )
        });
        // SAFETY: checks fit.
        if has_cb && nruns > 0 && unsafe { mpost_can_fit(&*a, nruns) } {
            for r in &runs[..nruns as usize] {
                // SAFETY: notes entity.
                crate::try_status!(unsafe {
                    sift_rs_f2a_mpost_note(a, part_id, r.entity_id, gidx, err)
                });
            }
            return SiftStatus::Ok;
        }
    }
    // SAFETY: degrades to coarse.
    unsafe { mpost_degrade_granule(a, part_id, hr) };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_mpost_note_rows`.
///
/// # Safety
/// `a` and `h` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_mpost_note_rows(
    a: *mut SiftMpostAccC,
    part_id: u64,
    gidx: u32,
    members: *const i64,
    member_null: *const u8,
    n: u32,
    h: *const SiftScopeGranHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `h` is valid.
    let hr = unsafe { &*h };
    // SAFETY: checks eligibility.
    if !unsafe { mpost_begin_granule(a, part_id, hr, n > 0 && !members.is_null()) } {
        return SiftStatus::Ok;
    }
    let mut uniq = Vec::with_capacity(n as usize);
    for i in 0..(n as usize) {
        let is_null = !member_null.is_null() && {
            // SAFETY: `i < n`.
            unsafe { *member_null.add(i) != 0 }
        };
        if !is_null {
            // SAFETY: `i < n`.
            uniq.push(unsafe { *members.add(i) });
        }
    }
    if uniq.is_empty() {
        return SiftStatus::Ok;
    }
    uniq.sort_unstable();
    uniq.dedup();
    // SAFETY: checks fit.
    if !unsafe { mpost_can_fit(&*a, uniq.len() as u32) } {
        if hr.member.has_min_max {
            // SAFETY: notes coarse range from granule head.
            unsafe { sift_mpost_note_coarse(a, part_id, hr.member.min, hr.member.max) };
        } else {
            // SAFETY: notes coarse range from deduped rows.
            unsafe { sift_mpost_note_coarse(a, part_id, uniq[0], uniq[uniq.len() - 1]) };
        }
        return SiftStatus::Ok;
    }
    for &mem in &uniq {
        // SAFETY: notes member.
        crate::try_status!(unsafe { sift_rs_f2a_mpost_note(a, part_id, mem, gidx, err) });
    }
    SiftStatus::Ok
}

/// C-ABI export for `sift_mpost_build_layout`.
///
/// # Safety
/// `parts`, `part_ids` (or null), and `pl` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mpost_build_layout(
    part_id: u64,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    pl: *mut SiftMpostLayoutC,
) {
    // SAFETY: records phase visit and zeroes `pl`.
    let plr = unsafe {
        sift_f2a_phase_visit_mpost(2);
        ptr::write_bytes(pl, 0, 1);
        &mut *pl
    };
    plr.part_id = part_id;
    let mut cnt = 0usize;
    for e in 0..(nparts as usize) {
        // SAFETY: `e < nparts`.
        let pe = unsafe { &*parts.add(e) };
        let pid = if !part_ids.is_null() {
            // SAFETY: `e < nparts`.
            unsafe { *part_ids.add(e) }
        } else {
            0
        };
        if pe.part_gen != 0 && pe.ngranules > 0 && pid == part_id {
            cnt += 1;
        }
    }
    if cnt == 0 {
        return;
    }
    // SAFETY: allocates PG-owned spans array.
    let spans =
        unsafe { palloc(cnt * size_of::<SiftMpostSpanC>(), false) }.cast::<SiftMpostSpanC>();
    plr.spans = spans;
    let mut local = 0u32;
    let mut hash: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut ns = 0usize;
    for e in 0..(nparts as usize) {
        // SAFETY: `e < nparts`.
        let pe = unsafe { &*parts.add(e) };
        let pid = if !part_ids.is_null() {
            // SAFETY: `e < nparts`.
            unsafe { *part_ids.add(e) }
        } else {
            0
        };
        if pe.part_gen != 0 && pe.ngranules > 0 && pid == part_id {
            // SAFETY: `ns < cnt`.
            unsafe {
                *spans.add(ns) = SiftMpostSpanC {
                    global_base: pe.base_granule_idx,
                    local_base: local,
                    ngranules: pe.ngranules,
                };
            }
            ns += 1;
            local += pe.ngranules;
            hash = hash.wrapping_mul(1_315_423_911) ^ pe.part_gen ^ (u64::from(pe.ngranules) << 32);
        }
    }
    plr.nspans = ns as u32;
    plr.ngranules = local;
    plr.gen_hash = hash;
}

/// C-ABI export for `sift_mpost_local_to_global`.
///
/// # Safety
/// `pl` and `global_out` must be valid.
pub unsafe extern "C" fn sift_mpost_local_to_global(
    pl: *const SiftMpostLayoutC,
    lg: u32,
    global_out: *mut u32,
) -> bool {
    // SAFETY: records phase visit and borrows `pl`.
    let plr = unsafe {
        sift_f2a_phase_visit_mpost(3);
        &*pl
    };
    let mut l = 0u32;
    let mut r = plr.nspans;
    while l < r {
        let m = l + ((r - l) >> 1);
        // SAFETY: `m < plr.nspans`.
        let sp = unsafe { &*plr.spans.add(m as usize) };
        if lg < sp.local_base {
            r = m;
        } else if lg >= sp.local_base + sp.ngranules {
            l = m + 1;
        } else {
            // SAFETY: `global_out` is valid.
            unsafe { *global_out = sp.global_base + (lg - sp.local_base) };
            return true;
        }
    }
    false
}

/// FFI entrypoint for `sift_mpost_mw_init`.
///
/// # Safety
/// `w` and `mcxt` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_mw_init(
    w: *mut SiftMpostWriterC,
    mcxt: *mut HostMemCtx,
    pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `w`.
    let wr = unsafe {
        ptr::write_bytes(w, 0, 1);
        &mut *w
    };
    // SAFETY: checks format version GUC.
    wr.use_v2 = unsafe { sift_f2a_mpost_write_v2() };
    let lim = if pool_limit > 0 {
        pool_limit
    } else {
        SIFT_SCOPE_POOL_INLINE
    };
    // SAFETY: initializes embedded data pool.
    crate::try_status!(unsafe {
        sift_f2a_scpool_init(wr.data.as_mut_ptr().cast::<c_void>(), mcxt, lim, err)
    });
    if !budget.is_null() {
        // SAFETY: attaches pool budget.
        unsafe {
            sift_f2a_scpool_attach_budget(
                wr.data.as_mut_ptr().cast::<c_void>(),
                budget.cast::<c_void>(),
            )
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn mw_push_block_inner(
    w: &mut SiftMpostWriterC,
    first_member: i64,
    bytes: *const u8,
    len: u32,
    nmem: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost(7) };
    // SAFETY: reads current data pool length.
    let data_off = unsafe { sift_f2a_scpool_len(w.data.as_ptr().cast::<c_void>()) };
    if len > 0 {
        // SAFETY: appends encoded block bytes to `w.data`.
        crate::try_status!(unsafe {
            sift_f2a_scpool_append(
                w.data.as_mut_ptr().cast::<c_void>(),
                bytes.cast::<c_void>(),
                u64::from(len),
                err,
            )
        });
    }
    // SAFETY: appends block entry to `w.blocks`.
    unsafe {
        crate::f2a_cube_ffi::pg_vec_push(
            &mut w.blocks,
            &mut w.nblocks,
            &mut w.bcap,
            16,
            SiftMemberPostBlockC {
                first_member,
                data_off,
                data_len: len,
                nmembers: nmem,
                flags: 0,
            },
        );
    }
    SiftStatus::Ok
}

fn varint_bytes(v: u64) -> u32 {
    if v < (1u64 << 7) {
        1
    } else if v < (1u64 << 14) {
        2
    } else if v < (1u64 << 21) {
        3
    } else if v < (1u64 << 28) {
        4
    } else if v < (1u64 << 35) {
        5
    } else if v < (1u64 << 42) {
        6
    } else if v < (1u64 << 49) {
        7
    } else if v < (1u64 << 56) {
        8
    } else {
        10
    }
}
