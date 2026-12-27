//! Direct Rust replacements for ping-pong and publish hooks formerly in
//! `src/host_pg/f2_l0_pg_slab.c`.

use crate::host::sift_maint_active_workers;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use super::{CPartAdmission, CPartDesc, sift_r3_l0_slab_write_part};

#[inline]
pub unsafe fn sift_fsm_note_orphans(loc: *const crate::f2::storage::l0::uniq::CRelFileLocator) {
    // SAFETY: forwards to canonical `fsm_rt_sweep::sift_fsm_note_orphans`.
    unsafe { crate::f2::manifest::fsm_rt_sweep::sift_fsm_note_orphans(loc) };
}

use crate::f2::storage::l0::ops::pg_slab::sift_r3_l0c_manifest_publish_try;
use crate::f2::storage::l0::ops::pg_stage::{
    sift_r3_sf_maint_here_available, sift_r3_sf_note_direct_l1,
};

#[inline]
pub unsafe fn sift_r3_l0c_maint_available() -> bool {
    unsafe { sift_r3_sf_maint_here_available() }
}
#[inline]
pub fn sift_r3_l0c_maint_active_workers() -> c_int {
    sift_maint_active_workers()
}
#[inline]
pub unsafe fn sift_r3_l0c_note_direct_l1() {
    unsafe { sift_r3_sf_note_direct_l1() };
}

pub unsafe fn sift_r3_l0c_encode_batches_try(
    rows: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    recs_out: *mut *mut *const c_char,
    lens_out: *mut *mut u32,
    sbufs_out: *mut *mut c_void,
    nrecs_out: *mut c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *recs_out = ptr::null_mut();
        *lens_out = ptr::null_mut();
        *sbufs_out = ptr::null_mut();
        *nrecs_out = 0;
        *ok_out = false;

        let n = crate::f2::storage::l0::ops::rb_n(rows).max(0) as usize;
        let sbufs = crate::f2::storage::abi::base::pg_alloc(
            ptr::null_mut(),
            (n + 1) * core::mem::size_of::<*mut c_void>(),
            true,
        )
        .cast::<*mut c_void>();
        if sbufs.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut nrecs = 0;
        let mut ok = false;
        let st = crate::guard::run_ffi(err, || {
            crate::f2::storage::l0::batch_codec::sift_rs_l0_encode_batches(
                rows, sbufs, &mut nrecs, &mut ok,
            )
        });
        sift_pg_base::try_status!(st);

        *sbufs_out = sbufs.cast();
        *nrecs_out = nrecs;
        *ok_out = ok;

        if ok && nrecs > 0 {
            let nr = nrecs as usize;
            let rp = crate::f2::storage::abi::base::pg_alloc(
                ptr::null_mut(),
                nr * core::mem::size_of::<*const c_char>(),
                false,
            )
            .cast::<*const c_char>();
            let lp = crate::f2::storage::abi::base::pg_alloc(ptr::null_mut(), nr * 4, false)
                .cast::<u32>();
            if rp.is_null() || lp.is_null() {
                return SiftStatus::ErrOom;
            }
            for i in 0..nr {
                let si =
                    &*(*sbufs.add(i)).cast::<crate::f2::storage::abi::granule::CStringInfoData>();

                *rp.add(i) = si.data;
                *lp.add(i) = si.len as u32;
            }

            *recs_out = rp;
            *lens_out = lp;
        }
        SiftStatus::Ok
    }
}

pub unsafe fn sift_r3_l0c_free_batches(sbufs: *mut c_void, nrecs: c_int) {
    if sbufs.is_null() {
        return;
    }
    let arr = sbufs.cast::<*mut c_void>();
    for i in 0..nrecs.max(0) as usize {
        let si_p = unsafe { *arr.add(i) };
        if !si_p.is_null() {
            let data =
                unsafe { (*si_p.cast::<crate::f2::storage::abi::granule::CStringInfoData>()).data };
            if !data.is_null() {
                unsafe { crate::c_host::sift_host_free(data) };
            }
            unsafe { crate::c_host::sift_host_free(si_p) };
        }
    }
    unsafe { crate::c_host::sift_host_free(sbufs) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_l0c_slab_publish_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    rb: *mut c_void,
    pages: *const u32,
    npages: c_int,
    started: *const u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut d: CPartDesc = core::mem::zeroed();
        let adm = CPartAdmission {
            before_write: None,
            arg: ptr::null_mut(),
            started: if !started.is_null() {
                *started as i64
            } else {
                0
            },
        };
        let adm_p = if !started.is_null() {
            &adm as *const CPartAdmission
        } else {
            ptr::null()
        };
        let mut admitted = false;
        let st = crate::guard::run_ffi(err, || {
            sift_r3_l0_slab_write_part(rel, part_id, spec, rb, &mut d, adm_p, &mut admitted)
        });
        if st != SiftStatus::Ok {
            let loc = crate::f2::storage::l0::uniq::sift_r3_uniq_rel_locator(rel);
            sift_fsm_note_orphans(&loc);
            return st;
        }
        if admitted {
            let np = npages.max(0) as usize;
            let exts: Vec<crate::f2::storage::abi::base::CExtent> = (0..np)
                .map(|i| crate::f2::storage::abi::base::CExtent {
                    start: *pages.add(i),
                    nblocks: 1,
                })
                .collect();
            let has_part = d.header_blk != INVALID_BLOCK_NUMBER;
            let key_sig = crate::f2::storage::root::entry::sift_f2_spec_key_sig(spec);
            let mut committed = false;
            let mut is_table = false;
            let st = sift_r3_l0c_manifest_publish_try(
                rel,
                part_id,
                key_lo,
                if has_part { &d } else { ptr::null() },
                key_sig,
                exts.as_ptr(),
                npages,
                &mut committed,
                &mut is_table,
                err,
            );
            if st != SiftStatus::Ok {
                if has_part && !committed {
                    crate::f2::storage::build::compact_hooks::sift_f2d_compact_release_outputs_quiet(
                        rel,
                        part_id,
                        (&raw mut d).cast(),
                        1,
                    );
                } else if !has_part {
                    let loc = crate::f2::storage::l0::uniq::sift_r3_uniq_rel_locator(rel);
                    sift_fsm_note_orphans(&loc);
                }
                return st;
            }
            if has_part {
                crate::host::sift_col_plan_synopsis_refresh(rel, is_table, true);
                let _ = crate::f2::storage::l0::ops::sift_r3_l0_hot_flush_post_try(
                    rel,
                    part_id,
                    true,
                    (d.level & 0xFF) as u8,
                    err,
                );
            }
        }
        *out = admitted;
        SiftStatus::Ok
    }
}
