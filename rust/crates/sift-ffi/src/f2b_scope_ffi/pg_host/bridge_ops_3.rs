//! `SIFT_HOST_TRY`-guarded Rust-to-Rust bridges replacing the old temporary C
//! trampolines (`sift_pg_over_*`, `sift_pg_scan_*`, `sift_pg_v3_*`,
//! `sift_pg_w4_*`, `sift_pg_dims_*`, `sift_pg_slot_*`, `sift_pg_decode_*`).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CSiftGranuleDesc, CSiftManifestScopeRef};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SiftScopeDirtyC, SiftScopeMetaC, SiftScopePairMapC, SiftScopeReadMaskC,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::added_rows::CSiftF2ScopeAdded;
use super::super::cfg_structs::CF2sGranView;
use super::super::dims_p1_ffi::{CSiftDimCand, CSiftScopeDimPlan};
use super::super::list_meas_rt::CVariantExcSummary;
use super::super::map_cells::CSiftStrCell;
use super::super::over_core::{CSiftF2ScopeCell, CSiftF2sSink, CSiftMeasMask};
use super::super::refresh_budget::CSiftF2PartDiff;
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_caches::CSiftScopeSpan;
use super::super::scope_structs::{CScopeDvGran, CScopeHandle, CScopeParts, CScopeSlot};
use super::super::store_structs::{CGenMap, CScopeCursor, CScopeGranSource};
use super::super::w5a_structs::{CScopeRowsFull, CScopeSlotFull};
use super::super::w6_structs::{CFuseScope, CScopeStorageFull};
use super::leaves_a::{
    sift_pg_mcxt_create, sift_pg_mcxt_of, sift_pg_mcxt_switch, sift_pg_w5a_store_time_cols,
};
use super::leaves_b::sift_pg_part_open_desc;
use super::{F2ScopeArgs, host_try_copy, pg_a};

#[allow(unused_imports)]
use super::bridge_ops::*;

pub(crate) unsafe fn sift_pg_v3_probe_pairs(
    heap: *mut c_void,
    rel: *mut c_void,
    cfg: *const c_void,
    snap: *mut c_void,
    km: *mut c_void,
    fkeys: *const i64,
    nfkeys: u32,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = super::super::twohop_rt::sift_f2s_probe_pairs(
                    heap,
                    rel,
                    cfg.cast(),
                    snap,
                    km,
                    fkeys,
                    nfkeys,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_probe_edited(
    p: *mut c_void,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = super::super::twohop_rt::sift_f2s_probe_edited(p.cast());
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_all_pair_edits(
    p: *mut c_void,
    ch_out: *mut *mut i64,
    n_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = super::super::cur_rt::sift_f2s_all_pair_edits(p.cast(), ch_out, n_out);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_range_resume_start(
    ow: *mut c_void,
    ord: i32,
    old: *const c_void,
    sn: *mut c_void,
    sm_out: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = super::super::cur_rt::sift_f2s_range_resume_start(
                    ow,
                    ord,
                    old.cast(),
                    sn,
                    sm_out,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_v3_checkpoint_changes(
    ow: *mut c_void,
    h: *mut c_void,
    cfg: *const c_void,
    old: *const c_void,
    sn: *mut c_void,
    d: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = super::super::cur_rt::sift_f2s_checkpoint_changes(
                    ow,
                    h,
                    cfg.cast(),
                    old.cast(),
                    sn,
                    d.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_fuse_pm_view(
    h: *mut c_void,
    fs: *const c_void,
    out: *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let fsp = &*fs.cast::<CFuseScope>();
                let base = h.cast::<u8>().add(fsp.pairs_off).cast::<c_void>();
                *out = super::super::pair_pages_rt::sift_f2s_pair_attach(
                    (&raw const fsp.pairs).cast(),
                    base,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_pck2_overlay_pm(
    sec: *const c_void,
    nkeys: u32,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = crate::f2a_cube_ffi::api_core::sift_pck2_overlay_pairmap(
                    sec.cast(),
                    ptr::null_mut(),
                    ptr::null(),
                    0,
                    nkeys,
                );
            },
            err,
        )
    }
}
