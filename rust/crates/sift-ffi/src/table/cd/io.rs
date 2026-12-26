//! Live C-ABI cutover for `src/table/f2/col_delta/io.c`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::table::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaChain};
use crate::table::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::table::cd::xlog::CSiftColDeltaAnchor;
use crate::table::common::{
    SIFT_CDDIR_CHAIN_MASK, SIFT_CDDIR_MAGIC, SIFT_CDDIR_VER, SIFT_CDLA_INDEXED_DIR,
};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_COL_DELTA_MAGIC;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_COL_DELTA_VERSION;
use crate::table::common::SIFT_CDPG_CHAIN_MASK;
const SIFT_CDPG_KNOWN: u16 = 0x003F;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHeadMaskInfo {
    pub has_tv_mask: bool,
    pub tv_mask: u32,
    pub has_tv_entries: bool,
    pub is_dir: bool,
    pub sum_ok: bool,
    pub used: u32,
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub anchor_npages: u32,
    pub chain_mask: u32,
}

use crate::table::pg_leaf::cd_exec::{
    cdi_fresh_entry_try as sift_r3_cdi_fresh_entry_try,
    cdi_head_mask_read_try as sift_r3_cdi_head_mask_read_try,
    cdi_load_map_pruned_try as sift_r3_cdi_load_map_pruned_try,
    cdi_load_pruned_try as sift_r3_cdi_load_pruned_try,
    cdi_part_att_bloom_try as sift_r3_cdi_part_att_bloom_try, cdi_plan_try as sift_r3_cdi_plan_try,
    cdi_read_captured_try as sift_r3_cdi_read_captured_try,
    cdi_stage_plan_try as sift_r3_cdi_stage_plan_try,
};

const _: () = {
    let _ = (
        SIFT_CDLA_INDEXED_DIR,
        core::mem::size_of::<CSiftColDeltaBatch>(),
        core::mem::size_of::<CSiftColDeltaAnchor>(),
        ptr::null::<c_char>(),
    );
};

/// Entrypoint for `sift_col_delta_head_mask`.
///
/// # Safety
/// `d`, `tv`, `mask_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_col_delta_head_mask(
    d: *mut c_void,
    tv: *const c_void,
    mask_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut info = CHeadMaskInfo::default();
        crate::guard::host_try(|eb| {
            // SAFETY: reads head block / tail view mask inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdi_head_mask_read_try(d, tv, &mut info, eb) }
        })?;
        let mask = if info.has_tv_mask {
            info.tv_mask
        } else if info.has_tv_entries || !info.sum_ok {
            u32::MAX
        } else if info.is_dir {
            if info.used >= 48
                && info.magic == SIFT_CDDIR_MAGIC
                && info.version == SIFT_CDDIR_VER
                && info.count >= info.anchor_npages
                && info.flags == SIFT_CDDIR_CHAIN_MASK
            {
                info.chain_mask
            } else {
                u32::MAX
            }
        } else if info.used >= 64
            && info.magic == SIFT_COL_DELTA_MAGIC
            && info.version == SIFT_COL_DELTA_VERSION
            && info.count == info.anchor_npages
            && (info.flags & SIFT_CDPG_CHAIN_MASK) != 0
            && (info.flags & !SIFT_CDPG_KNOWN) == 0
        {
            info.chain_mask
        } else {
            u32::MAX
        };
        // SAFETY: caller provides writable `mask_out`.
        unsafe { *mask_out = mask };
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_read_captured_chain`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_read_captured_chain(
    rel: *mut c_void,
    entry: *const c_void,
    tv: *const c_void,
    smv: u64,
    prune: *const CSiftColDeltaPrune,
    chain: *mut CSiftColDeltaChain,
    loaded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_cdi_read_captured_try(rel, entry, tv, smv, prune, chain, loaded_out, eb)
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_load_chain`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_load_chain(
    rel: *mut c_void,
    entry: *const c_void,
    smv: u64,
    chain: *mut CSiftColDeltaChain,
    loaded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_cdi_load_pruned_try(rel, entry, smv, ptr::null(), chain, loaded_out, eb)
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_load_map_pruned`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_delta_load_map_pruned(
    rel: *mut c_void,
    entry: *const c_void,
    tv: *const c_void,
    prune: *const CSiftColDeltaPrune,
    ngranules: u32,
    vis: *mut c_void,
    smv: u64,
    settled: *mut bool,
    map_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_cdi_load_map_pruned_try(
                    rel, entry, tv, prune, ngranules, vis, smv, settled, map_out, eb,
                )
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_part_att_bloom`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_delta_part_att_bloom(
    rel: *mut c_void,
    entry: *const c_void,
    tv: *const c_void,
    part: *const c_void,
    vis: *mut c_void,
    ver: u64,
    inputs: u64,
    bloom_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_cdi_part_att_bloom_try(
                    rel, entry, tv, part, vis, ver, inputs, bloom_out, eb,
                )
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_plan`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_plan(
    rel: *mut c_void,
    store: *mut c_void,
    loc: *const c_void,
    old: *mut c_void,
    new: *mut c_void,
    plan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdi_plan_try(rel, store, loc, old, new, plan, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_stage_plan`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_stage_plan(
    rel: *mut c_void,
    plan: *const c_void,
    cid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdi_stage_plan_try(rel, plan, cid, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_fresh_entry`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_fresh_entry(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out_entry: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdi_fresh_entry_try(rel, part_id, key_lo, out_entry, eb) }
        })?;
        Ok(())
    })
}
