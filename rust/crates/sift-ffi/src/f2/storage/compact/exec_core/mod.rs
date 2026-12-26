//! Live C-ABI cutover for `src/col/f2/compact/{wide,dead,ranges,inputs,outputs,neighbours,join}.c`.

pub mod adopt_api;
pub mod batch_api;
pub mod compact_api;
pub mod drop_api;
pub mod f2cv_op;
pub mod f2cv_vac_op;
pub mod hybrid_api;
pub mod hybrid_dict_api;
pub mod hybrid_emit_api;
pub mod hybrid_encode_api;
pub mod hybrid_init_api;
pub mod hybrid_point_api;
pub mod hybrid_write_api;
pub mod online_host;
pub mod par_api;
pub mod pg_leaves;
pub mod pg_try;
pub mod plan_api;
pub mod rust_deps;
pub mod sink_host;
pub mod vac_maint_api;
pub mod vac_maint_ops;
pub mod vac_par_api;
pub mod vac_pg_leaves;
pub mod vac_req_plan_api;
pub mod vac_run_api;
pub mod vac_run_clean;
pub mod vac_run_ops;
pub mod write_host;
pub mod xform_lineage_api;
pub mod xform_log_api;
pub mod xform_rcache_api;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::{
    SIFT_BOUND_BYTES, SIFT_PART_EXT_KEY_MARKS, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PART_FLAG_TIME_COLD, SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNKEYED,
};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SiftSectionTag;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{
    CDvGran, CExtent, CGranuleDesc, CPartHeaderData, INVALID_BLOCK_NUMBER,
    SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_UNFROZEN, pg_alloc, pg_free, sift_f2d_part_section,
    sift_f2d_xid_fxid_at, sift_f2d_xid_horizon_status, sift_f2d_xid_horizon_value,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactIn, CSiftEpochSink, CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_ffi::{sift_f2_spec_key_sig, sift_rs_f2_part_key_sig};
use crate::f2d_storage_ffi::{err_from_buf, invalid_err, oom_err};
use crate::ffi_guard;

const PART_DESC_SIZE: usize = 312;
use crate::f2::storage::abi::consts::PART_ENTRY_SIZE;
const COMPACT_IN_SIZE: usize = 416;
use crate::f2::storage::abi::consts::SIFT_H_ABORTED;
use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_NEW;
use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_OLD;
use crate::f2::storage::abi::consts::SIFT_PAG_BUDGET_SLACK;
use crate::f2::storage::abi::consts::SIFT_PARTITION_MERGE_BYTES;
const SIFT_JOIN_MICRO_GRAN_DIV: u64 = 8;
#[allow(unused_imports)]
use crate::f2::consts::SEC_DERIVED_LIST;
#[allow(unused_imports)]
use crate::f2::consts::SEC_KLL;
#[allow(unused_imports)]
use crate::f2::consts::SEC_PREAGG;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCompactDead {
    pub all: *mut *mut u64,
    pub settled: *mut *mut u64,
    pub committed: *mut *mut u64,
    pub stripped: u64,
    pub stream_len: u32,
    pub unsettled: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CCompactDead>() == 40);

use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_granule_rows;
use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::{
    sift_f2d_compact_release_part_try, sift_f2d_dv_release_try, sift_f2d_mf_find_key_try,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_xid_horizon_next;
use crate::r3_f2_gp_ffi::f2d_rust_hooks_e::{
    sift_f2d_compact_adopt_dicts_try, sift_f2d_compact_dv_walk_bits_try,
    sift_f2d_compact_open_input_raw_try, sift_f2d_compact_output_row_cap,
    sift_f2d_compact_ranges_begin_try, sift_f2d_compact_ranges_end,
    sift_f2d_compact_ranges_overlap_try, sift_f2d_compact_release_outputs_quiet,
    sift_f2d_compact_release_outputs_try,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_f::{
    sift_f2d_compact_join_outputs_try, sift_f2d_compact_join_scratch_try, sift_f2d_partentry_idle,
    sift_f2d_parts_joinable_try,
};

use crate::f2d_storage_ffi::stor_pg::{
    sift_f2d_compact_drop_cols_wide_try, sift_f2d_compact_drop_row_wide_try,
    sift_f2d_compact_merge_neighbours_try, sift_f2d_compact_read_one_input_try,
    sift_f2d_spool_read_desc_try,
};

/* ---- 1. compact/wide.c ---- */

/// # Safety
/// Direct C-ABI entrypoint for `sift_compact_drop_row_wide`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_drop_row_wide(
    rel: *mut c_void,
    rb: *const c_void,
    r: c_int,
    ev: *mut c_void,
) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            sift_rs_compact_drop_row_wide(rel, rb, r, ev, eb)
        });
    }
}

pub unsafe extern "C" fn sift_rs_compact_drop_row_wide(
    rel: *mut c_void,
    rb: *const c_void,
    r: c_int,
    ev: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: releases wide refs of row `r` under SIFT_HOST_TRY.
            unsafe { sift_f2d_compact_drop_row_wide_try(rel, rb, r, ev, eb) }
        })?;
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_drop_cols_wide`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_drop_cols_wide`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_drop_cols_wide(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
    p_3: c_int,
    p_4: c_int,
    p_5: *mut *mut CExtent,
    p_6: *mut c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_compact_drop_cols_wide(p_0, p_1, p_2, p_3, p_4, p_5, p_6, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_compact_drop_cols_wide(
    rel: *mut c_void,
    v: *const c_void,
    remap: *const c_void,
    r0: c_int,
    r1: c_int,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: releases dropped columns' wide refs under SIFT_HOST_TRY.
            unsafe { sift_f2d_compact_drop_cols_wide_try(rel, v, remap, r0, r1, rel_ext, nrel, eb) }
        })?;
        Ok(())
    })
}

/* ---- 2. compact/dead.c ---- */

/// # Safety
/// Direct C-ABI entrypoint for `sift_compact_bits_of`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_bits_of(
    rel: *mut c_void,
    d: *const c_void,
    ngranules: u32,
    grows: *const u16,
    hc: *mut c_void,
) -> CCompactDead {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, CCompactDead::default(), |dead, eb| {
            sift_rs_compact_bits_of(rel, d, ngranules, grows, hc, dead, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_compact_bits_of(
    rel: *mut c_void,
    d: *const c_void,
    ngranules: u32,
    grows: *const u16,
    hc: *mut c_void,
    dead_out: *mut CCompactDead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: zeroes `dead_out`.
        unsafe { *dead_out = CCompactDead::default() };
        // SAFETY: `d` points to a valid `SiftPartDesc`.
        let dr = unsafe { &*d.cast::<CSiftPartDesc>() };
        if dr.dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(());
        }
        let flags = dr.flags;
        let dv_max_xid = dr.dv_max_xid;
        // SAFETY: reads horizon from `hc`.
        let horizon = unsafe { sift_f2d_xid_horizon_value(hc) };
        let sealed = (flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0 && dv_max_xid < horizon;
        let ng = ngranules.max(1) as usize;
        let ptr_bytes = ng * core::mem::size_of::<*mut u64>();
        // SAFETY: allocates bitmap pointer arrays in CurrentMemoryContext.
        let all = unsafe { pg_alloc(ptr::null_mut(), ptr_bytes, true) }.cast::<*mut u64>();
        if all.is_null() {
            return Err(oom_err());
        }
        let (settled, committed) = if sealed {
            (all, all)
        } else {
            // SAFETY: allocates separate `settled` and `committed` arrays.
            let s = unsafe { pg_alloc(ptr::null_mut(), ptr_bytes, true) }.cast::<*mut u64>();
            // SAFETY: allocates `committed`.
            let c = unsafe { pg_alloc(ptr::null_mut(), ptr_bytes, true) }.cast::<*mut u64>();
            if s.is_null() || c.is_null() {
                return Err(oom_err());
            }
            (s, c)
        };
        // SAFETY: initializes `dead_out`.
        unsafe {
            (*dead_out).all = all;
            (*dead_out).settled = settled;
            (*dead_out).committed = committed;
            if sealed {
                (*dead_out).stripped = dv_max_xid;
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: walks DV stream and populates bitmaps under SIFT_HOST_TRY.
            unsafe {
                sift_f2d_compact_dv_walk_bits_try(
                    rel, d, ngranules, grows, hc, sealed, dead_out, eb,
                )
            }
        })?;
        let _ = (
            sift_f2d_xid_horizon_next,
            sift_f2d_xid_horizon_status,
            sift_f2d_xid_fxid_at,
            SIFT_H_COMMITTED_OLD,
            SIFT_H_COMMITTED_NEW,
            SIFT_H_ABORTED,
            core::mem::size_of::<CDvGran>(),
        );
        Ok(())
    })
}

/* ---- 3. compact/ranges.c ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_ranges_begin`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_ranges_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_ranges_begin(
    p_0: *mut c_void,
    p_1: u32,
    p_2: *const c_void,
    p_3: *const c_void,
    p_4: c_int,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_compact_ranges_begin(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_compact_ranges_begin(
    rel: *mut c_void,
    part_id: u32,
    spec: *const c_void,
    parts: *const c_void,
    n: c_int,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: creates key range cache under SIFT_HOST_TRY.
            unsafe { sift_f2d_compact_ranges_begin_try(rel, part_id, spec, parts, n, out_ptr, eb) }
        })?;
        Ok(())
    })
}

/// # Safety
/// `ranges` is null or created by `sift_compact_ranges_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_ranges_end(ranges: *mut c_void) {
    if !ranges.is_null() {
        // SAFETY: releases range cache memory.
        unsafe { sift_f2d_compact_ranges_end(ranges) };
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_granules_overlap` / `sift_compact_pruning_gain`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_pruning_gain`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_pruning_gain(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_rs_compact_ranges_overlap(p_0, p_1, p_2, true, out, eb)
        })
    }
}

pub(crate) unsafe fn sift_rs_compact_ranges_overlap(
    ranges: *mut c_void,
    a: *const c_void,
    b: *const c_void,
    pruning: bool,
    out_ov: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: checks key-mark overlap under SIFT_HOST_TRY.
        let st =
            unsafe { sift_f2d_compact_ranges_overlap_try(ranges, a, b, pruning, out_ov, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let _ = SIFT_PART_EXT_KEY_MARKS;
        Ok(())
    })
}

/* ---- 4. compact/inputs.c ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_read_inputs`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_read_inputs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_read_inputs(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u8,
    p_3: c_int,
    p_4: *const u64,
    p_5: c_int,
    p_6: *mut c_void,
    p_7: *mut c_void,
) -> *mut u8 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_compact_read_inputs(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_compact_read_inputs(
    rel: *mut c_void,
    part_id: u64,
    parts: *const u8,
    nparts: c_int,
    gens: *const u64,
    ngens: c_int,
    hc: *mut c_void,
    source: *mut c_void,
    out_ptr: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ngens < 1 {
            return Err(invalid_err(format!(
                "sift: a compaction of partition {part_id} needs at least one part generation"
            )));
        }
        let ng = ngens as usize;
        // SAFETY: allocates zeroed `SiftCompactIn[ngens]` in CurrentMemoryContext.
        let ins = unsafe { pg_alloc(ptr::null_mut(), ng * COMPACT_IN_SIZE, true) };
        if ins.is_null() {
            return Err(oom_err());
        }
        let mut by_gen: Vec<(u64, usize)> = Vec::new();
        if !gens.is_null() && nparts > 0 {
            by_gen.reserve(nparts as usize);
            let parts_p = parts.cast::<CSiftPartDesc>();
            for i in 0..(nparts as usize) {
                // SAFETY: `i < nparts`.
                let pg = unsafe { (*parts_p.add(i)).part_gen };
                by_gen.push((pg, i));
            }
            by_gen.sort_unstable_by_key(|&(g, _)| g);
        }
        for i in 0..ng {
            // SAFETY: `ins[i]` stride 416.
            let dst = unsafe { ins.add(i * COMPACT_IN_SIZE) };
            let found: *const c_void = if !source.is_null() {
                crate::guard::host_try(|eb| {
                    // SAFETY: reads `SiftPartDesc` from spool into `dst`.
                    unsafe { sift_f2d_spool_read_desc_try(source, dst, eb) }
                })?;
                dst.cast::<c_void>()
            } else {
                // SAFETY: `i < ngens`.
                let want = unsafe { *gens.add(i) };
                match by_gen.binary_search_by_key(&want, |&(g, _)| g) {
                    Ok(pos) => {
                        // SAFETY: `by_gen[pos].1 < nparts`.
                        unsafe { parts.add(by_gen[pos].1 * PART_DESC_SIZE) }.cast::<c_void>()
                    }
                    Err(_) => {
                        return Err(sift_host::SiftError::HostPropagate {
                            msg: format!(
                                "sift: partition {part_id} has no part of generation {want}"
                            ),
                            detail: String::new(),
                            hint: String::new(),
                        });
                    }
                }
            };
            crate::guard::host_try(|eb| {
                // SAFETY: opens input part, reads granule dir/remap/dead bits under SIFT_HOST_TRY.
                unsafe { sift_f2d_compact_read_one_input_try(rel, part_id, found, hc, dst, eb) }
            })?;
        }
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = ins };
        Ok(())
    })
}

/// # Safety
/// `ins` holds `ngens` 416-byte `SiftCompactIn` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_any_packed_slot(ins: *const u8, ngens: c_int) -> bool {
    let ins_p = ins.cast::<CSiftCompactIn>();
    for i in 0..(ngens.max(0) as usize) {
        // SAFETY: `i < ngens`.
        let fl = unsafe { (*ins_p.add(i)).d.flags };
        if (fl & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
            return true;
        }
    }
    false
}

pub(crate) mod ext;
pub use ext::*;
