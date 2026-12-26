//! Live C-ABI cutover replacing `src/col/f2/build/commit.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{Ordering, fence};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_realloc;
use crate::f2d_storage_ffi::abi::{CPartDesc, CPendDelRec};
use crate::r3_f2_gp_ffi::build_ffi::stream_finish::part_stream_release_parts_impl;
use crate::r3_f2_gp_ffi::build_ffi::{
    CBuildPtr, CBuildRange, CBuildRangeOut, CManifestEdit, INVALID_DSA_POINTER,
    SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT, f2rel_spec, sift_r3_bs_alloc_grow_try,
    sift_r3_bs_build_budget, sift_r3_bs_count_stream_part, sift_r3_bs_del_route_try,
    sift_r3_bs_dsa_alloc_try, sift_r3_bs_dsa_free_try, sift_r3_bs_dsa_get_address,
    sift_r3_bs_fuse_attach_try, sift_r3_bs_fuse_begin_try, sift_r3_bs_fuse_can_begin_try,
    sift_r3_bs_fuse_decide_try, sift_r3_bs_fuse_end_try, sift_r3_bs_fuse_finish_try,
    sift_r3_bs_fuse_flush_try, sift_r3_bs_fuse_part_try, sift_r3_bs_manifest_commit_many_try,
    sift_r3_bs_needs_unique_sort_try, sift_r3_bs_shred_reset_keys_try, sift_r3_bs_stage_begin_try,
    sift_r3_bs_stage_dsa, sift_r3_bs_stage_end_try, sift_r3_bs_stage_merge_try,
    sift_r3_bs_stage_p1_summary, sift_r3_bs_stage_plan_claims_try,
    sift_r3_bs_stage_set_shared_codecs,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::{err_from_buf, mcxt_alloc, scope_alloc, scope_free, status_from_eb};

#[inline]
fn run_status(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

#[inline]
fn check_host(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

unsafe fn range_reserve(
    bs: CBuildPtr,
    dsa: *mut c_void,
    ref_slot: *mut u64,
    cap: *mut usize,
    used: usize,
    need: usize,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller holds exclusive ownership of the range's output slot.
    unsafe {
        if need > *cap {
            let mut eb = SiftErrBuf::zeroed();
            let mut bytes = 0usize;
            check_host(
                sift_r3_bs_alloc_grow_try(*cap, need, &mut bytes, &mut eb),
                &eb,
            )?;
            if !dsa.is_null() {
                let mut next = INVALID_DSA_POINTER;
                check_host(
                    sift_r3_bs_dsa_alloc_try(dsa, bytes, &mut next, &mut eb),
                    &eb,
                )?;
                if *ref_slot != INVALID_DSA_POINTER {
                    let dst = sift_r3_bs_dsa_get_address(dsa, next).cast::<u8>();
                    let src = sift_r3_bs_dsa_get_address(dsa, *ref_slot).cast::<u8>();
                    if used > 0 {
                        ptr::copy_nonoverlapping(src, dst, used);
                    }
                    check_host(sift_r3_bs_dsa_free_try(dsa, *ref_slot, &mut eb), &eb)?;
                }
                *ref_slot = next;
            } else {
                let cur = *ref_slot as *mut c_void;
                let p = if !cur.is_null() {
                    let q = sift_host_realloc(cur, ptr::null_mut(), bytes, &mut eb);
                    if q.is_null() {
                        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                    }
                    q
                } else {
                    mcxt_alloc(bs.cx(), bytes, false)?
                };
                *ref_slot = p as u64;
            }
            *cap = bytes;
        }
        if !dsa.is_null() {
            Ok(sift_r3_bs_dsa_get_address(dsa, *ref_slot))
        } else {
            Ok(*ref_slot as *mut c_void)
        }
    }
}

unsafe fn range_parts(out: *const CBuildRangeOut, dsa: *mut c_void) -> *const CPartDesc {
    // SAFETY: `out` is a valid `SiftF2BuildRangeOut`.
    unsafe {
        if (*out).nparts == 1 {
            &(*out).desc as *const CPartDesc
        } else if !dsa.is_null() {
            sift_r3_bs_dsa_get_address(dsa, (*out).parts_ref).cast::<CPartDesc>()
        } else {
            (*out).parts_ref as *const CPartDesc
        }
    }
}

unsafe fn range_free(out: *mut CBuildRangeOut, dsa: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `out` is a valid `SiftF2BuildRangeOut`.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        if (*out).parts_cap != 0 {
            if !dsa.is_null() {
                check_host(sift_r3_bs_dsa_free_try(dsa, (*out).parts_ref, &mut eb), &eb)?;
            } else {
                scope_free((*out).parts_ref as *mut c_void);
            }
        }
        if (*out).dels_cap != 0 {
            if !dsa.is_null() {
                check_host(sift_r3_bs_dsa_free_try(dsa, (*out).dels_ref, &mut eb), &eb)?;
            } else {
                scope_free((*out).dels_ref as *mut c_void);
            }
        }
        ptr::write_bytes(out, 0, 1);
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_use_ranges(
    bs: *mut c_void,
    ranges: *const CBuildRange,
    n: c_int,
) {
    // SAFETY: `bs` is a valid `SiftF2Build`.
    unsafe {
        let b = CBuildPtr(bs.cast());
        scope_free((*b.splits()).cast_mut().cast());
        *b.splits() = ranges;
        *b.ranges() = n;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_use_range_out(bs: *mut c_void, out: *mut CBuildRangeOut) {
    // SAFETY: `bs` is a valid `SiftF2Build`.
    unsafe {
        *CBuildPtr(bs.cast()).range_out() = out;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_refresh_budget(
    bs: *mut c_void,
    nparticipants: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let mut eb = SiftErrBuf::zeroed();
        let mut sort = false;
        check_host(
            sift_r3_bs_needs_unique_sort_try(bs, &mut sort, &mut eb),
            &eb,
        )?;
        *b.nparticipants() = nparticipants;
        *b.budget() = sift_r3_bs_build_budget(nparticipants, if sort { 2 } else { 1 });
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_build_stage_begin`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_begin(
    bs: *mut c_void,
    parallel: bool,
    direct_spill: bool,
    est_stage_bytes: usize,
    worker_id: c_int,
    nparticipants: c_int,
    dsa: *mut c_void,
    fileset: *mut c_void,
    slots: *mut c_void,
    shared_pool_used: *mut c_void,
    #[cfg(feature = "testing")] stats: *mut c_void,
) {
    #[cfg(not(feature = "testing"))]
    let stats = ptr::null_mut();
    unsafe {
        crate::r3_f2_gp_ffi::build_ffi::stage_abi::sift_r3_st_phase_visit(7);
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_build_stage_begin(
                bs,
                parallel,
                direct_spill,
                est_stage_bytes,
                worker_id,
                nparticipants,
                dsa,
                fileset,
                slots,
                shared_pool_used,
                stats,
                eb,
            )
        });
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_stage_begin(
    bs: *mut c_void,
    parallel: bool,
    direct_spill: bool,
    est_stage_bytes: usize,
    worker_id: c_int,
    nparticipants: c_int,
    dsa: *mut c_void,
    fileset: *mut c_void,
    slots: *mut c_void,
    shared_pool_used: *mut c_void,
    stats: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(b.cx());
        let res = (|| {
            if !parallel {
                let bytes = (*b.ranges() as usize) * core::mem::size_of::<CBuildRangeOut>();
                *b.range_out() = scope_alloc(bytes, true)?.cast::<CBuildRangeOut>();
            }
            let mut eb = SiftErrBuf::zeroed();
            let mut st = ptr::null_mut();
            check_host(
                sift_r3_bs_stage_begin_try(
                    b.index(),
                    b.f(),
                    *b.splits(),
                    *b.ranges(),
                    *b.budget() as usize,
                    parallel,
                    direct_spill,
                    est_stage_bytes,
                    worker_id,
                    nparticipants,
                    dsa,
                    fileset,
                    slots,
                    shared_pool_used,
                    stats,
                    &mut st,
                    &mut eb,
                ),
                &eb,
            )?;
            *b.stage() = st;
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        res
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_stage_p1_summary(bs: *const c_void) -> *mut c_void {
    // SAFETY: `bs` is a valid `SiftF2Build`.
    unsafe {
        let st = *CBuildPtr(bs.cast_mut().cast()).stage();
        if st.is_null() {
            ptr::null_mut()
        } else {
            sift_r3_bs_stage_p1_summary(st)
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_stage_set_shared_codecs(
    bs: *mut c_void,
    sc: *mut c_void,
) {
    // SAFETY: `bs` is a valid `SiftF2Build`.
    unsafe {
        let st = *CBuildPtr(bs.cast()).stage();
        if !st.is_null() {
            sift_r3_bs_stage_set_shared_codecs(st, sc);
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_stage_plan_claims(
    bs: *const c_void,
    claims: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let st = *CBuildPtr(bs.cast_mut().cast()).stage();
        check_host(sift_r3_bs_stage_plan_claims_try(st, claims, &mut eb), &eb)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_stage_merge(
    bs: *mut c_void,
    claims: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let st = *b.stage();
        if st.is_null() {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_bs_stage_merge_try(st, bs, claims, &mut eb), &eb)?;
        let fuse = *b.fuse();
        if !fuse.is_null() {
            check_host(sift_r3_bs_fuse_flush_try(fuse, &mut eb), &eb)?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_stage_end(
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let st = *b.stage();
        *b.stage() = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_bs_stage_end_try(st, false, &mut eb), &eb)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_index(bs: *const c_void) -> *mut c_void {
    // SAFETY: `bs` is a valid `SiftF2Build`.
    unsafe { CBuildPtr(bs.cast_mut().cast()).index() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_rel(bs: *const c_void) -> *const c_void {
    // SAFETY: `bs` is a valid `SiftF2Build`.
    unsafe { CBuildPtr(bs.cast_mut().cast()).f().cast() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_part_id(bs: *const c_void, range: c_int) -> u64 {
    // SAFETY: `bs` is a valid `SiftF2Build` and `range` is in bounds.
    unsafe { (*(*CBuildPtr(bs.cast_mut().cast()).splits()).add(range as usize)).id }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_record_part(
    bs: *mut c_void,
    range: c_int,
    desc: *const CPartDesc,
    ended: *const CPendDelRec,
    nended: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let out = (*b.range_out()).add(range as usize);
        let dsa = sift_r3_bs_stage_dsa(*b.stage());
        let mut eb = SiftErrBuf::zeroed();
        let fuse = *b.fuse();
        if !fuse.is_null() {
            let pid = (*(*b.splits()).add(range as usize)).id;
            check_host(
                sift_r3_bs_fuse_part_try(fuse, range, pid, desc, &mut eb),
                &eb,
            )?;
        }
        if nended > 0 {
            let used = ((*out).ndels as usize) * core::mem::size_of::<CPendDelRec>();
            let bytes = (nended as usize) * core::mem::size_of::<CPendDelRec>();
            let dels = range_reserve(
                b,
                dsa,
                &mut (*out).dels_ref,
                &mut (*out).dels_cap,
                used,
                used + bytes,
            )?
            .cast::<CPendDelRec>();
            ptr::copy_nonoverlapping(ended, dels.add((*out).ndels as usize), nended as usize);
            (*out).ndels += nended;
        }
        if (*out).nparts == 0 {
            (*out).desc = *desc;
        } else {
            let sz = core::mem::size_of::<CPartDesc>();
            let used = ((*out).nparts as usize) * sz;
            let parts = range_reserve(
                b,
                dsa,
                &mut (*out).parts_ref,
                &mut (*out).parts_cap,
                used,
                used + sz,
            )?
            .cast::<CPartDesc>();
            if (*out).nparts == 1 {
                *parts = (*out).desc;
            }
            *parts.add((*out).nparts as usize) = *desc;
        }
        (*out).nparts += 1;
        fence(Ordering::Release);
        (*out).has_part = true;
        sift_r3_bs_count_stream_part();
        *b.parts_written() += 1;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_fuse_begin(
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        if !(*b.fuse()).is_null() {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        let mut can = false;
        check_host(
            sift_r3_bs_fuse_can_begin_try(b.index(), &mut can, &mut eb),
            &eb,
        )?;
        if can {
            let mut fz = ptr::null_mut();
            let npart = (*b.nparticipants()).max(1);
            check_host(
                sift_r3_bs_fuse_begin_try(
                    b.heap(),
                    b.index(),
                    *b.ranges(),
                    npart,
                    &mut fz,
                    &mut eb,
                ),
                &eb,
            )?;
            *b.fuse() = fz;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_fuse_decide(
    bs: *mut c_void,
    sc: *const c_void,
    nparticipants: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let fz = *b.fuse();
        if !fz.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let mut ok = false;
            check_host(
                sift_r3_bs_fuse_decide_try(fz, sc, nparticipants, &mut ok, &mut eb),
                &eb,
            )?;
            if !ok {
                check_host(sift_r3_bs_fuse_end_try(fz, false, &mut eb), &eb)?;
                *b.fuse() = ptr::null_mut();
            }
        }
        *out = *b.fuse();
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_fuse_attach(
    bs: *mut c_void,
    at: *mut c_void,
    fs: *mut c_void,
    who: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let mut eb = SiftErrBuf::zeroed();
        let mut fz = ptr::null_mut();
        check_host(
            sift_r3_bs_fuse_attach_try(b.heap(), b.index(), at, fs, who, &mut fz, &mut eb),
            &eb,
        )?;
        *b.fuse() = fz;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_fuse_end(
    bs: *mut c_void,
    leader: bool,
    concurrent: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let fz = *b.fuse();
        if fz.is_null() {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        if leader {
            let mode = if concurrent {
                SIFT_SCOPEREF_PREBUILT
            } else {
                SIFT_SCOPEREF_ACTIVE
            };
            let mut fused = 0u32;
            check_host(
                sift_r3_bs_fuse_finish_try(fz, mode, &mut fused, &mut eb),
                &eb,
            )?;
            *b.scopes_fused() = fused;
        }
        check_host(sift_r3_bs_fuse_end_try(fz, false, &mut eb), &eb)?;
        *b.fuse() = ptr::null_mut();
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_drop(
    bs: *mut c_void,
    unwind: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        let fz = *b.fuse();
        let st = *b.stage();
        *b.fuse() = ptr::null_mut();
        *b.stage() = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        if !fz.is_null() {
            check_host(sift_r3_bs_fuse_end_try(fz, unwind, &mut eb), &eb)?;
        }
        check_host(sift_r3_bs_stage_end_try(st, unwind, &mut eb), &eb)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_abort_ranged(
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        if bs.is_null() {
            return Ok(());
        }
        let b = CBuildPtr(bs.cast());
        if *b.ranged_committed() || (*b.stage()).is_null() {
            return Ok(());
        }
        let dsa = sift_r3_bs_stage_dsa(*b.stage());
        let ranges = *b.ranges();
        for r in 0..ranges as usize {
            let out = (*b.range_out()).add(r);
            if (*out).has_part {
                let pid = (*(*b.splits()).add(r)).id;
                part_stream_release_parts_impl(
                    b.index(),
                    pid,
                    range_parts(out, dsa),
                    (*out).nparts,
                );
            }
            range_free(out, dsa)?;
        }
        *b.ranged_committed() = true;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_build_commit_ranged(
    bs: *mut c_void,
    out_any: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        if (*b.stage()).is_null() {
            *out_any = false;
            return Ok(());
        }
        let dsa = sift_r3_bs_stage_dsa(*b.stage());
        let ranges = *b.ranges() as usize;
        let edits = scope_alloc(ranges * core::mem::size_of::<CManifestEdit>(), true)?
            .cast::<CManifestEdit>();
        let mut nedits: c_int = 0;
        for r in 0..ranges {
            let out = (*b.range_out()).add(r);
            if !(*out).has_part {
                continue;
            }
            let sp = &*(*b.splits()).add(r);
            let e = &mut *edits.add(nedits as usize);
            e.part_id = sp.id;
            e.key_lo = sp.lo.as_ptr();
            e.add_parts = range_parts(out, dsa);
            e.nadd = (*out).nparts;
            nedits += 1;
        }
        let mut eb = SiftErrBuf::zeroed();
        if nedits > 0 {
            let st = sift_r3_bs_manifest_commit_many_try(b.index(), edits, nedits, &mut eb);
            if st != SiftStatus::Ok {
                scope_free(edits.cast());
                return Err(err_from_buf(st, &eb));
            }
        }
        *b.ranged_committed() = true;
        scope_free(edits.cast());
        let spec = f2rel_spec(b.f());
        for r in 0..ranges {
            let out = (*b.range_out()).add(r);
            if (*out).ndels > 0 {
                let sp = &*(*b.splits()).add(r);
                let recs = if !dsa.is_null() {
                    sift_r3_bs_dsa_get_address(dsa, (*out).dels_ref).cast::<CPendDelRec>()
                } else {
                    (*out).dels_ref as *const CPendDelRec
                };
                check_host(
                    sift_r3_bs_del_route_try(
                        b.index(),
                        sp.id,
                        sp.lo.as_ptr(),
                        recs,
                        (*out).ndels,
                        spec,
                        &mut eb,
                    ),
                    &eb,
                )?;
            }
            range_free(out, dsa)?;
        }
        check_host(sift_r3_bs_shred_reset_keys_try(b.index(), &mut eb), &eb)?;
        *out_any = nedits > 0;
        Ok(())
    })
}
