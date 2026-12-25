//! Split from `agg_read.rs` (slab, zones, vet, part_why, fetch).

//! Rust-migrated `agg/read.c` (`f2agg_*`) cutover, eliminating `f2as_scan_hooks_ext.c`
//! and the `agg/read.c` hooks in `f2as_arms_hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC};
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::live_rows_mask;

use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftCell as CdCell;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
    CSiftRowBuf,
};
use crate::f2d_storage_ffi::granule_abi::CZone;
use crate::f2d_storage_ffi::prune_ffi::{
    CF2TimeWin, sift_f2_entry_meets_time, sift_f2_part_meets_time,
};
use crate::f2d_storage_ffi::pull_prune_ffi::{
    sift_f2_time_window_clean_flags, sift_rs_f2_time_window_clean,
};
use crate::f2d_storage_ffi::view_api::{
    sift_f2_decode_keyp, sift_f2_decode_payloads, sift_f2_decode_view,
};
use crate::f2e_f2agg_ffi::colstat::sift_agg_vis_part_settled;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::sink_ext_image::CSiftStrCell;
use crate::r3_f2_fm_ffi::col_delta_idx::sift_rs_cdi_walk_group;
use crate::r3_f2_fm_ffi::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_patches_all,
};
use crate::r3_f2as_ffi::pg_leaf::{
    CF2AggGran, CF2AggGranState, CSiftTidIndexEntry, SIFT_COL_TID_IDX, cd_att_bit,
    cd_patch_iter_empty, cd_patch_next, cdi_gran_remaps, dvd_part_takes, key_row_present,
    pdel_may_hit, rd_off, sift_f2agg_mcxt_create, sift_f2as_pg_cd_view_tail,
    sift_f2as_pg_cdi_changes, sift_f2as_pg_cdi_patch_granule, sift_f2as_pg_cdi_remap_tids,
    sift_f2as_pg_cdi_snapshot_map, sift_f2as_pg_col_rel, sift_f2as_pg_dv_mask64,
    sift_f2as_pg_f2_rel, sift_f2as_pg_f2agg_pin_attach, sift_f2as_pg_gran_read,
    sift_f2as_pg_l0_slab_read, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open,
    sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_open,
    sift_f2as_pg_rel_close_pair, sift_f2as_pg_rel_open_pair, sift_f2as_pg_rowbuf_view,
    sift_f2as_pg_stage_plan_init, sift_f2as_pg_vet_begin, sift_f2as_pg_vet_end,
    sift_f2as_pg_vet_fetch, sift_f2as_pg_vet_mask, sift_f2as_pg_xid_cache_init,
    sift_r3_pg_mcxt_switch, wr_off,
};
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out, sift_host_pg_mcxt_delete};

const OFF_CTX_INDEX: usize = 8;
const OFF_CTX_F: usize = 24;
const OFF_CTX_SCHEMA: usize = 32;
const OFF_CTX_SNAP: usize = 56;
const OFF_CTX_VET: usize = 72;

const OFF_PART_CX: usize = 0;
const OFF_PART_D: usize = 16;
const OFF_PART_PIN: usize = 24;
const OFF_PART_CD: usize = 112;
const OFF_PART_NGRANULES: usize = 120;

const SIFT_VET_NONE: c_int = 0;
const SIFT_VET_UNSETTLED: c_int = 2;
const SIFT_VET_L0_SLAB: c_int = 4;
const SIFT_VET_COL_DELTA: c_int = 5;
use sift_abi::format::SIFT_ZONE_NONE;

struct GrpLeavesCtx {
    parent: *const i16,
    ncols: c_int,
    seen: *mut bool,
}

use crate::r3_f2as_ffi::agg_read::{read_live_rows_impl, read_view_of};

/// # Safety
/// `c`, `e`, `px`, `leaves`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_slab(
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    px: *const c_void,
    sorted: bool,
    leaves: *const c_int,
    nleaves: c_int,
    out: *mut CF2AggGran,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
    let snap = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_SNAP) };
    let f = unsafe { &*rd_off::<*const CSiftF2Rel>(c, OFF_CTX_F) };
    let schema = unsafe { &*rd_off::<*const CSiftColSchema>(c, OFF_CTX_SCHEMA) };
    let ncols = f.ncols.max(1) as usize;
    let mut want = vec![false; ncols];
    for i in 0..nleaves.max(0) as usize {
        let lf = unsafe { *leaves.add(i) } as usize;
        if lf < ncols {
            want[lf] = true;
        }
    }
    if sorted && !f.spec.sort_cols.is_null() {
        for k in 0..f.spec.nsort.max(0) as usize {
            let sc = usize::from(unsafe { *f.spec.sort_cols.add(k) });
            if sc < ncols {
                want[sc] = true;
            }
        }
    }
    let mut rb: *mut CSiftRowBuf = ptr::null_mut();
    let _ = unsafe {
        sift_f2as_pg_l0_slab_read(
            index,
            (*e).part_id,
            e,
            l0_head,
            &mut rb,
            &f.spec,
            snap,
            want.as_ptr(),
            sorted,
            err,
        )
    };
    if err_failed(err) || rb.is_null() {
        return err_status(err);
    }
    let r = unsafe { &*rb };
    let rn = r.n.max(0) as usize;
    let views = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            (schema.ncols.max(1) as usize) * size_of::<CColView>(),
            8,
            true,
        )
    }
    .cast::<CColView>();
    for i in 0..nleaves.max(0) as usize {
        let lf = unsafe { *leaves.add(i) };
        let lfu = lf as usize;
        let v = unsafe { sift_f2as_pg_rowbuf_view(rb, lf, err) };
        if err_failed(err) {
            return err_status(err);
        }
        unsafe { *views.add(lfu) = v };
        if !f.key_leaf.is_null() && unsafe { *f.key_leaf.add(lfu) } {
            let kp = unsafe { host_alloc_in(ptr::null_mut(), rn.max(1), 1, false) }.cast::<bool>();
            let null_col = unsafe { *r.isnull.add(lfu) };
            let tag_col = if !r.tag.is_null() {
                unsafe { *r.tag.add(lfu) }
            } else {
                ptr::null_mut()
            };
            for row in 0..rn {
                let isnull = unsafe { *null_col.add(row) };
                let tg = if !tag_col.is_null() {
                    unsafe { *tag_col.add(row) }
                } else {
                    0
                };
                unsafe { *kp.add(row) = key_row_present(isnull, tg) };
            }
            unsafe { (*views.add(lfu)).keyp = kp };
        }
    }
    let words = rn.div_ceil(64) + 1;
    let live =
        unsafe { host_alloc_in(ptr::null_mut(), words * size_of::<u64>(), 8, false) }.cast::<u64>();
    unsafe { read_live_rows_impl(live, r.n, ptr::null(), px, r.tid, !px.is_null()) };
    unsafe {
        *out = CF2AggGran {
            n: r.n,
            _pad0: 0,
            views,
            tid: r.tid,
            live,
        };
    }
    err_status(err)
}

/// # Safety
/// `c`, `p`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_zones(
    c: *mut c_void,
    p: *const c_void,
    leaf: c_int,
    out: *mut *mut CZone,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let index = unsafe { rd_off::<*mut c_void>(c, OFF_CTX_INDEX) };
    let pin = unsafe { rd_off::<*mut CSiftF2PartPin>(p, OFF_PART_PIN) };
    let pz = unsafe { sift_f2as_pg_pin_aux(index, pin, 3, leaf as u32, err) }.cast::<CZone>();
    if err_failed(err) || pz.is_null() {
        return unsafe { finish_out(out, err, ptr::null_mut()) };
    }
    let cd = unsafe { rd_off::<*mut CSiftColDeltaPartMap>(p, OFF_PART_CD) };
    if cd.is_null() {
        return unsafe { finish_out(out, err, pz.cast_mut()) };
    }
    let pcx = unsafe { rd_off::<*mut HostMemCtx>(p, OFF_PART_CX) };
    let ngran = unsafe { rd_off::<u32>(p, OFF_PART_NGRANULES) };
    let z = unsafe { host_alloc_in(pcx, (ngran as usize) * size_of::<CZone>(), 8, false) }
        .cast::<CZone>();
    unsafe { ptr::copy_nonoverlapping(pz, z, ngran as usize) };
    let bit = cd_att_bit((leaf + 1) as i16);
    for g in 0..ngran {
        let gm = unsafe { sift_f2as_pg_cdi_changes(cd, g) };
        if !gm.is_null() && (unsafe { (*gm).attnum_bloom } & bit) != 0 {
            unsafe { (*z.add(g as usize)).flags = SIFT_ZONE_NONE };
        }
    }
    unsafe { finish_out(out, err, z) }
}

/// # Safety
/// `c`, `tid`, `mask`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_vet(
    c: *mut c_void,
    tid: *const u64,
    n: c_int,
    why: c_int,
    mask: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let vet = unsafe { c.cast::<u8>().add(OFF_CTX_VET).cast::<c_void>() };
    let r = unsafe { sift_f2as_pg_vet_mask(vet, tid, n, why, mask, err) };
    unsafe { finish_out(out, err, r) }
}

/// Direct Rust export of `f2agg_part_why` (`read.c`).
///
/// # Safety
/// `c`, `p` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2agg_part_why(c: *mut c_void, p: *const c_void) -> c_int {
    if p.is_null() {
        return SIFT_VET_L0_SLAB;
    }
    let d = unsafe { rd_off::<*const c_void>(p, OFF_PART_D) };
    let vet = unsafe { c.cast::<u8>().add(OFF_CTX_VET).cast::<c_void>() };
    if unsafe { sift_agg_vis_part_settled(vet, d) } {
        return SIFT_VET_NONE;
    }
    let cd = unsafe { rd_off::<*const c_void>(p, OFF_PART_CD) };
    if !cd.is_null() {
        SIFT_VET_COL_DELTA
    } else {
        SIFT_VET_UNSETTLED
    }
}

/// # Safety
/// `c`, `attnos`, `values`, `isnull`, `out`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2agg_fetch(
    c: *mut c_void,
    addr: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut u64,
    isnull: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let vet = unsafe { c.cast::<u8>().add(OFF_CTX_VET).cast::<c_void>() };
    let ok = unsafe { sift_f2as_pg_vet_fetch(vet, addr, attnos, n, values, isnull, err) };
    unsafe { finish_out(out, err, ok) }
}
