use crate::c::sift_host_realloc;
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::core::build::check_host;
use crate::f2::storage::build::core::stream_finish::part_stream_release_parts_impl;
use crate::f2::storage::build::core::{
    CBuildPtr, CBuildRange, CBuildRangeOut, CManifestEdit, INVALID_DSA_POINTER,
    SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT, f2rel_spec, sift_r3_bs_alloc_grow_try,
    sift_r3_bs_count_stream_part, sift_r3_bs_dsa_alloc_try, sift_r3_bs_dsa_free_try,
    sift_r3_bs_dsa_get_address, sift_r3_bs_fuse_attach_try, sift_r3_bs_fuse_begin_try,
    sift_r3_bs_fuse_can_begin_try, sift_r3_bs_fuse_decide_try, sift_r3_bs_fuse_end_try,
    sift_r3_bs_fuse_finish_try, sift_r3_bs_fuse_flush_try, sift_r3_bs_fuse_part_try,
    sift_r3_bs_manifest_commit_many_try, sift_r3_bs_needs_unique_sort_try,
    sift_r3_bs_shred_reset_keys_try,
};
use crate::f2::storage::common::{
    err_from_buf, mcxt_alloc, scope_alloc, scope_free, status_from_eb,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{Ordering, fence};
use sift_abi::{HostF2Build, PgDsaArea, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
unsafe fn range_reserve(
    bs: CBuildPtr,
    dsa: *mut PgDsaArea,
    ref_slot: &mut u64,
    cap: &mut usize,
    used: usize,
    need: usize,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        if need > *cap {
            let bytes = sift_r3_bs_alloc_grow_try(*cap, need)?;
            if !dsa.is_null() {
                let next = sift_r3_bs_dsa_alloc_try(dsa, bytes)?;
                if *ref_slot != INVALID_DSA_POINTER {
                    let dst = sift_r3_bs_dsa_get_address(dsa, next).cast::<u8>();
                    let src = sift_r3_bs_dsa_get_address(dsa, *ref_slot).cast::<u8>();
                    if used > 0 {
                        sift_pg_base::guard::copy_opt(src, dst, used);
                    }
                    sift_r3_bs_dsa_free_try(dsa, *ref_slot)?;
                }
                *ref_slot = next;
            } else {
                let mut eb = SiftErrBuf::default();
                let cur = *ref_slot as *mut u8;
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
            Ok((*ref_slot as *mut u8).cast())
        }
    }
}
unsafe fn range_parts(out: *const CBuildRangeOut, dsa: *mut PgDsaArea) -> *const CPartDesc {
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
unsafe fn range_free(out: *mut CBuildRangeOut, dsa: *mut PgDsaArea) -> Result<(), SiftError> {
    unsafe {
        if (*out).parts_cap != 0 {
            if !dsa.is_null() {
                sift_r3_bs_dsa_free_try(dsa, (*out).parts_ref)?;
            } else {
                scope_free((*out).parts_ref as *mut u8);
            }
        }
        if (*out).dels_cap != 0 {
            if !dsa.is_null() {
                sift_r3_bs_dsa_free_try(dsa, (*out).dels_ref)?;
            } else {
                scope_free((*out).dels_ref as *mut u8);
            }
        }
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_use_ranges(
    bs: *mut HostF2Build,
    ranges: *const CBuildRange,
    n: c_int,
) {
    unsafe {
        let b = CBuildPtr(bs.cast());
        scope_free((*b.splits()).cast_mut());
        *b.splits() = ranges;
        *b.ranges() = n;
    }
}
pub unsafe fn sift_r3_f2_build_use_range_out(bs: *mut HostF2Build, out: *mut CBuildRangeOut) {
    unsafe { *CBuildPtr(bs.cast()).range_out() = out };
}
pub unsafe fn sift_r3_f2_build_refresh_budget(
    bs: *mut HostF2Build,
    nparticipants: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let sort = sift_r3_bs_needs_unique_sort_try(bs)?;
        *b.nparticipants() = nparticipants;
        *b.budget() = crate::f2::storage::build::core::build::exports::sift_r3_f2_build_budget(
            nparticipants,
            if sort { 2 } else { 1 },
        );
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_begin(
    bs: *mut HostF2Build,
    parallel: bool,
    direct_spill: bool,
    est_stage_bytes: usize,
    worker_id: c_int,
    nparticipants: c_int,
    dsa: *mut PgDsaArea,
    fileset: *mut c_void,
    slots: *mut c_void,
    shared_pool_used: *mut c_void,
    #[cfg(feature = "testing")] stats: *mut c_void,
) {
    #[cfg(not(feature = "testing"))]
    let stats: *mut u8 = ptr::null_mut();
    unsafe {
        crate::f2::storage::build::core::stage_abi::sift_r3_st_phase_visit(7);
        pg_global::result(|| {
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
                stats.cast(),
            )
        });
    }
}

pub unsafe fn sift_r3_f2_build_stage_begin(
    bs: *mut HostF2Build,
    parallel: bool,
    direct_spill: bool,
    est_stage_bytes: usize,
    worker_id: c_int,
    nparticipants: c_int,
    dsa: *mut PgDsaArea,
    fileset: *mut c_void,
    slots: *mut c_void,
    shared_pool_used: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(b.cx());
        let res = (|| {
            if !parallel {
                let bytes = (*b.ranges() as usize) * core::mem::size_of::<CBuildRangeOut>();
                *b.range_out() = scope_alloc(bytes, true)?.cast::<CBuildRangeOut>();
            }
            let mut eb = SiftErrBuf::default();
            let mut st = ptr::null_mut();
            check_host(
                crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_begin(
                    b.index().cast(),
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
                    slots.cast(),
                    shared_pool_used.cast(),
                    stats,
                    &mut st,
                    &mut eb,
                ),
                &eb,
            )?;
            *b.stage() = st.cast();
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        res
    }
}
pub unsafe fn sift_r3_f2_build_stage_p1_summary(bs: *const HostF2Build) -> *mut c_void {
    unsafe {
        let st = *CBuildPtr(bs.cast_mut().cast()).stage();
        if st.is_null() {
            ptr::null_mut()
        } else {
            crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_p1_summary(st.cast())
        }
    }
}
pub unsafe fn sift_r3_f2_build_stage_set_shared_codecs(bs: *mut HostF2Build, sc: *mut c_void) {
    unsafe {
        let st = *CBuildPtr(bs.cast()).stage();
        if !st.is_null() {
            crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_set_shared_codecs(
                st.cast(),
                sc,
            );
        }
    }
}
pub unsafe fn sift_r3_f2_build_stage_plan_claims(
    bs: *const HostF2Build,
    claims: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = *CBuildPtr(bs.cast_mut().cast()).stage();
        check_host(
            crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_plan_claims(
                st.cast(),
                claims.cast(),
                &mut eb,
            ),
            &eb,
        )
    }
}
pub unsafe fn sift_r3_f2_build_stage_merge(
    bs: *mut HostF2Build,
    claims: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let st = *b.stage();
        if st.is_null() {
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let st_rc = if !claims.is_null() {
            crate::f2::storage::build::core::stage_merge::sift_r3_f2_stage_merge_parallel(
                st.cast(),
                bs,
                claims.cast(),
                &mut eb,
            )
        } else {
            crate::f2::storage::build::core::stage_merge::sift_r3_f2_stage_merge_serial(
                st.cast(),
                bs,
                &mut eb,
            )
        };
        check_host(st_rc, &eb)?;
        let fuse = *b.fuse();
        if !fuse.is_null() {
            sift_r3_bs_fuse_flush_try(fuse)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_stage_end(bs: *mut HostF2Build) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let st = *b.stage();
        *b.stage() = ptr::null_mut();
        crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_close(st.cast(), false);
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_index(bs: *const HostF2Build) -> *mut c_void {
    unsafe { CBuildPtr(bs.cast_mut().cast()).index() }
}
pub unsafe fn sift_r3_f2_build_rel(bs: *const HostF2Build) -> *const c_void {
    unsafe { CBuildPtr(bs.cast_mut().cast()).f().cast() }
}
pub unsafe fn sift_r3_f2_build_part_id(bs: *const HostF2Build, range: c_int) -> u64 {
    unsafe { (*(*CBuildPtr(bs.cast_mut().cast()).splits()).add(range as usize)).id }
}
pub unsafe fn sift_r3_f2_build_record_part(
    bs: *mut HostF2Build,
    range: c_int,
    desc: &CPartDesc,
    ended: *const CPendDelRec,
    nended: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let out = (*b.range_out()).add(range as usize);
        let dsa = crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_dsa(
            (*b.stage()).cast(),
        );
        let fuse = *b.fuse();
        if !fuse.is_null() {
            let pid = (*(*b.splits()).add(range as usize)).id;
            sift_r3_bs_fuse_part_try(fuse, range, pid, desc)?;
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
            sift_pg_base::guard::copy_opt(
                ended,
                dels.add((*out).ndels as usize),
                nended.max(0) as usize,
            );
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
    }
}
pub unsafe fn sift_r3_f2_build_fuse_begin(bs: *mut HostF2Build) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        if !(*b.fuse()).is_null() {
            return Ok(());
        }
        if sift_r3_bs_fuse_can_begin_try(b.index().cast())? {
            let npart = (*b.nparticipants()).max(1);
            *b.fuse() =
                sift_r3_bs_fuse_begin_try(b.heap().cast(), b.index().cast(), *b.ranges(), npart)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_fuse_decide(
    bs: *mut HostF2Build,
    sc: *const c_void,
    nparticipants: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let fz = *b.fuse();
        if !fz.is_null() && !sift_r3_bs_fuse_decide_try(fz, sc, nparticipants)? {
            sift_r3_bs_fuse_end_try(fz, false)?;
            *b.fuse() = ptr::null_mut();
        }
        Ok(*b.fuse())
    }
}
pub unsafe fn sift_r3_f2_build_fuse_attach(
    bs: *mut HostF2Build,
    at: *mut c_void,
    fs: *mut c_void,
    who: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        *b.fuse() = sift_r3_bs_fuse_attach_try(b.heap().cast(), b.index().cast(), at, fs, who)?;
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_fuse_end(
    bs: *mut HostF2Build,
    leader: bool,
    concurrent: bool,
) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let fz = *b.fuse();
        if fz.is_null() {
            return Ok(());
        }
        if leader {
            let mode = if concurrent {
                SIFT_SCOPEREF_PREBUILT as i32
            } else {
                SIFT_SCOPEREF_ACTIVE as i32
            };
            *b.scopes_fused() = sift_r3_bs_fuse_finish_try(fz, mode)?;
        }
        sift_r3_bs_fuse_end_try(fz, false)?;
        *b.fuse() = ptr::null_mut();
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_drop(bs: *mut HostF2Build, unwind: bool) -> Result<(), SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        let fz = *b.fuse();
        let st = *b.stage();
        *b.fuse() = ptr::null_mut();
        *b.stage() = ptr::null_mut();
        if !fz.is_null() {
            sift_r3_bs_fuse_end_try(fz, unwind)?;
        }
        crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_close(st.cast(), unwind);
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_abort_ranged(bs: *mut HostF2Build) -> Result<(), SiftError> {
    unsafe {
        if bs.is_null() {
            return Ok(());
        }
        let b = CBuildPtr(bs.cast());
        if *b.ranged_committed() || (*b.stage()).is_null() {
            return Ok(());
        }
        let dsa = crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_dsa(
            (*b.stage()).cast(),
        );
        let ranges = *b.ranges();
        for r in 0..ranges as usize {
            let out = (*b.range_out()).add(r);
            if (*out).has_part {
                let pid = (*(*b.splits()).add(r)).id;
                part_stream_release_parts_impl(
                    b.index().cast(),
                    pid,
                    range_parts(out, dsa),
                    (*out).nparts,
                );
            }
            range_free(out, dsa)?;
        }
        *b.ranged_committed() = true;
        Ok(())
    }
}
pub unsafe fn sift_r3_f2_build_commit_ranged(bs: *mut HostF2Build) -> Result<bool, SiftError> {
    unsafe {
        let b = CBuildPtr(bs.cast());
        if (*b.stage()).is_null() {
            return Ok(false);
        }
        let dsa = crate::f2::storage::build::core::stage::exports::sift_r3_f2_stage_dsa(
            (*b.stage()).cast(),
        );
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
        if nedits > 0 {
            if let Err(e) = sift_r3_bs_manifest_commit_many_try(b.index().cast(), edits, nedits) {
                scope_free(edits);
                return Err(e);
            }
        }
        *b.ranged_committed() = true;
        scope_free(edits);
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
                let mut blk = 0u32;
                crate::f2::storage::l0::del::route_slab::sift_r3_del_route(
                    b.index().cast(),
                    sp.id,
                    sp.lo.as_ptr(),
                    recs,
                    (*out).ndels,
                    spec.cast(),
                    &mut blk,
                )?;
            }
            range_free(out, dsa)?;
        }
        sift_r3_bs_shred_reset_keys_try(b.index().cast())?;
        Ok(nedits > 0)
    }
}
