pub mod adopt_api;
pub mod batch_api;
pub mod compact_api;
pub mod drop_api;
pub mod f2cv_op;
pub mod f2cv_vac_op;
pub mod hybrid;
pub mod online;
pub mod par_api;
pub mod pg_leaves;
pub mod pg_try;
pub mod plan_api;
pub mod rust_deps;
pub mod sink;
pub mod vac;
pub mod write;
pub mod xform_lineage_api;
pub mod xform_log_api;
pub mod xform_rcache_api;
use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::base::{
    CDvGran, CExtent, CGranuleDesc, CPartHeaderData, INVALID_BLOCK_NUMBER,
    SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_UNFROZEN, pg_alloc, sift_f2d_part_section,
    sift_f2d_xid_fxid_at, sift_f2d_xid_horizon_status, sift_f2d_xid_horizon_value,
};
use crate::f2::storage::abi::structs::{
    CSiftCompactIn, CSiftEpochSink, CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::common::{invalid_err, oom_err};
use crate::f2::storage::root::entry::{sift_f2_spec_key_sig, sift_rs_f2_part_key_sig};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::{
    SIFT_BOUND_BYTES, SIFT_PART_EXT_KEY_MARKS, SIFT_PART_FLAG_PACKED_SLOT,
    SIFT_PART_FLAG_TIME_COLD, SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNKEYED,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
const PART_DESC_SIZE: usize = 312;
use crate::f2::storage::abi::consts::PART_ENTRY_SIZE;
const COMPACT_IN_SIZE: usize = 416;
use crate::f2::storage::abi::consts::{
    SIFT_H_ABORTED, SIFT_H_COMMITTED_NEW, SIFT_H_COMMITTED_OLD, SIFT_PAG_BUDGET_SLACK,
    SIFT_PARTITION_MERGE_BYTES,
};
const SIFT_JOIN_MICRO_GRAN_DIV: u64 = 8;
use crate::f2::consts::{SEC_DERIVED_LIST, SEC_KLL, SEC_PREAGG};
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
use crate::f2::storage::build::compact_hooks::{
    SiftF2dCompactDvWalkBitsTryArgs, sift_f2d_compact_adopt_dicts_try,
    sift_f2d_compact_dv_walk_bits_try, sift_f2d_compact_open_input_raw_try,
    sift_f2d_compact_output_row_cap, sift_f2d_compact_ranges_begin_try,
    sift_f2d_compact_ranges_end, sift_f2d_compact_ranges_overlap_try,
    sift_f2d_compact_release_outputs_quiet, sift_f2d_compact_release_outputs_try,
};
use crate::f2::storage::build::delta_hooks::{
    SiftF2dCompactJoinOutputsTryArgs, SiftF2dCompactJoinScratchTryArgs,
    sift_f2d_compact_join_outputs_try, sift_f2d_compact_join_scratch_try, sift_f2d_partentry_idle,
    sift_f2d_parts_joinable_try,
};
use crate::f2::storage::build::hooks::sift_f2d_granule_rows;
use crate::f2::storage::build::metadata_hooks::sift_f2d_xid_horizon_next;
use crate::f2::storage::build::pruning_hooks::{
    sift_f2d_compact_release_part_try, sift_f2d_dv_release_try, sift_f2d_mf_find_key_try,
};
use crate::f2::storage::root::stor::{
    sift_f2d_compact_drop_cols_wide_try, sift_f2d_compact_drop_row_wide_try,
    sift_f2d_compact_merge_neighbours_try, sift_f2d_compact_read_one_input_try,
    sift_f2d_spool_read_desc_try,
};
/* ---- 1. compact/wide.c ---- */
pub unsafe fn sift_compact_drop_row_wide(
    rel: *mut HostRel,
    rb: *const c_void,
    r: c_int,
    ev: *mut c_void,
) {
    unsafe { pg_result(rel, || sift_rs_compact_drop_row_wide(rel, rb, r, ev)) };
}
pub unsafe fn sift_rs_compact_drop_row_wide(
    rel: *mut HostRel,
    rb: *const c_void,
    r: c_int,
    ev: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2d_compact_drop_row_wide_try(rel, rb, r, ev) }?;
    Ok(())
}
pub unsafe fn sift_compact_drop_cols_wide(
    p_0: *mut HostRel,
    p_1: *const c_void,
    p_2: *const c_void,
    p_3: c_int,
    p_4: c_int,
    p_5: *mut *mut CExtent,
    p_6: *mut c_int,
) {
    unsafe {
        pg_result(p_0, || {
            sift_rs_compact_drop_cols_wide(p_0, p_1, p_2, p_3, p_4, p_5, p_6)
        })
    };
}
pub unsafe fn sift_rs_compact_drop_cols_wide(
    rel: *mut HostRel,
    v: *const c_void,
    remap: *const c_void,
    r0: c_int,
    r1: c_int,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2d_compact_drop_cols_wide_try(rel, v, remap, r0, r1, rel_ext, nrel) }?;
    Ok(())
}
/* ---- 2. compact/dead.c ---- */
pub unsafe fn sift_compact_bits_of(
    rel: *mut HostRel,
    d: *const c_void,
    ngranules: u32,
    grows: *const u16,
    hc: *mut c_void,
) -> CCompactDead {
    unsafe {
        pg_result_out(rel, CCompactDead::default(), |dead| {
            sift_rs_compact_bits_of(rel, d, ngranules, grows, hc, dead)
        })
    }
}
pub unsafe fn sift_rs_compact_bits_of(
    rel: *mut HostRel,
    d: *const c_void,
    ngranules: u32,
    grows: *const u16,
    hc: *mut c_void,
    dead_out: *mut CCompactDead,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *dead_out = CCompactDead::default();
        let dr = &*d.cast::<CSiftPartDesc>();
        if dr.dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(());
        }
        let (flags, dv_max_xid) = (dr.flags, dr.dv_max_xid);
        let horizon = sift_f2d_xid_horizon_value(hc);
        let sealed = (flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0 && dv_max_xid < horizon;
        let ng = ngranules.max(1) as usize;
        let ptr_bytes = ng * core::mem::size_of::<*mut u64>();
        let all = pg_alloc(ptr::null_mut(), ptr_bytes, true).cast::<*mut u64>();
        if all.is_null() {
            return Err(oom_err());
        }
        let (settled, committed) = if sealed {
            (all, all)
        } else {
            let s = pg_alloc(ptr::null_mut(), ptr_bytes, true).cast::<*mut u64>();
            let c = pg_alloc(ptr::null_mut(), ptr_bytes, true).cast::<*mut u64>();
            if s.is_null() || c.is_null() {
                return Err(oom_err());
            }
            (s, c)
        };
        (*dead_out).all = all;
        (*dead_out).settled = settled;
        (*dead_out).committed = committed;
        if sealed {
            (*dead_out).stripped = dv_max_xid;
        }
        sift_pg_base::guard::call_host(|__err| {
            sift_f2d_compact_dv_walk_bits_try(SiftF2dCompactDvWalkBitsTryArgs {
                rel,
                d,
                _ngranules: ngranules,
                grows,
                hc,
                sealed,
                dead: dead_out,
                err: __err,
            })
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
    }
}
/* ---- 3. compact/ranges.c ---- */
pub unsafe fn sift_compact_ranges_begin(
    p_0: *mut HostRel,
    p_1: u32,
    p_2: *const sift_pg_base::abi::CSiftPartSpec,
    p_3: *const c_void,
    p_4: c_int,
) -> *mut c_void {
    unsafe {
        pg_result_out(p_0, core::ptr::null_mut(), |out| {
            sift_rs_compact_ranges_begin(p_0, p_1, p_2, p_3, p_4, out)
        })
    }
}
pub unsafe fn sift_rs_compact_ranges_begin(
    rel: *mut HostRel,
    part_id: u32,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    parts: *const c_void,
    n: c_int,
    out_ptr: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_f2d_compact_ranges_begin_try(
            rel, part_id, spec, parts, n, out_ptr
        ))
    }?;
    Ok(())
}
pub unsafe fn sift_compact_ranges_end(ranges: *mut c_void) {
    if !ranges.is_null() {
        unsafe { sift_f2d_compact_ranges_end(ranges) };
    }
}
pub(crate) unsafe fn sift_rs_compact_ranges_overlap(
    ranges: *mut c_void,
    a: *const c_void,
    b: *const c_void,
    pruning: bool,
    out_ov: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_f2d_compact_ranges_overlap_try(ranges, a, b, pruning, out_ov, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    let _ = SIFT_PART_EXT_KEY_MARKS;
    Ok(())
}
/* ---- 4. compact/inputs.c ---- */
#[derive(Debug)]
pub struct SiftCompactReadInputsArgs {
    pub p_0: *mut HostRel,
    pub p_1: u64,
    pub p_2: *const u8,
    pub p_3: c_int,
    pub p_4: *const u64,
    pub p_5: c_int,
    pub p_6: *mut c_void,
    pub p_7: *mut c_void,
}
pub unsafe fn sift_compact_read_inputs(
    SiftCompactReadInputsArgs {
        p_0,
        p_1,
        p_2,
        p_3,
        p_4,
        p_5,
        p_6,
        p_7,
    }: SiftCompactReadInputsArgs,
) -> *mut u8 {
    unsafe {
        pg_result_out(p_0, core::ptr::null_mut(), |out| {
            sift_rs_compact_read_inputs(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                SiftRsCompactReadInputsArgs {
                    hc: p_6,
                    source: p_7,
                    out_ptr: out,
                },
            )
        })
    }
}
#[derive(Debug)]
pub struct SiftRsCompactReadInputsArgs {
    pub hc: *mut c_void,
    pub source: *mut c_void,
    pub out_ptr: *mut *mut u8,
}
pub unsafe fn sift_rs_compact_read_inputs(
    rel: *mut HostRel,
    part_id: u64,
    parts: *const u8,
    nparts: c_int,
    gens: *const u64,
    ngens: c_int,
    SiftRsCompactReadInputsArgs {
        hc,
        source,
        out_ptr,
    }: SiftRsCompactReadInputsArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if ngens < 1 {
            return Err(invalid_err(format!(
                "sift: a compaction of partition {part_id} needs at least one part generation"
            )));
        }
        let ng = ngens as usize;
        let ins = pg_alloc(ptr::null_mut(), ng * COMPACT_IN_SIZE, true);
        if ins.is_null() {
            return Err(oom_err());
        }
        let mut by_gen: Vec<(u64, usize)> = Vec::new();
        if !gens.is_null() && nparts > 0 {
            by_gen.reserve(nparts as usize);
            let parts_p = parts.cast::<CSiftPartDesc>();
            for i in 0..(nparts as usize) {
                let pg = (*parts_p.add(i)).part_gen;
                by_gen.push((pg, i));
            }
            sift_host::sort::sort_unstable_by_key(&mut by_gen[..], |&(g, _)| g);
        }
        for i in 0..ng {
            let dst = ins.add(i * COMPACT_IN_SIZE);
            let found: *const c_void = if !source.is_null() {
                sift_f2d_spool_read_desc_try(source, dst)?;
                dst.cast::<c_void>()
            } else {
                let want = *gens.add(i);
                match by_gen.binary_search_by_key(&want, |&(g, _)| g) {
                    Ok(pos) => parts.add(by_gen[pos].1 * PART_DESC_SIZE).cast::<c_void>(),
                    Err(_) => {
                        return Err(sift_host::SiftError::new(
                            sift_host::SiftErrorKind::HostPropagate {
                                msg: format!(
                                    "sift: partition {part_id} has no part of generation {want}"
                                ),
                                detail: String::new(),
                                hint: String::new(),
                            },
                        ));
                    }
                }
            };
            sift_f2d_compact_read_one_input_try(rel, part_id, found, hc, dst)?;
        }
        *out_ptr = ins;
        Ok(())
    }
}
pub unsafe fn sift_compact_any_packed_slot(ins: *const u8, ngens: c_int) -> bool {
    let ins_p = ins.cast::<CSiftCompactIn>();
    for i in 0..(ngens.max(0) as usize) {
        let fl = unsafe { (*ins_p.add(i)).d.flags };
        if (fl & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
            return true;
        }
    }
    false
}
pub mod part_io;
pub use crate::storage::compact::runner::part_io::*;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_compact_exec_core: sift_pg_base::FnTable<14> =
    sift_pg_base::FnTable([
        plan_api::sift_compact_candidates as *const ::core::ffi::c_void,
        plan_api::sift_compact_plan_chained_cut as *const ::core::ffi::c_void,
        vac::maint_api::sift_f2_compact_policy as *const ::core::ffi::c_void,
        vac::maint_api::sift_f2_l0_crowded as *const ::core::ffi::c_void,
        vac::maint_api::sift_f2_maint_note_flushes as *const ::core::ffi::c_void,
        vac::maint_api::sift_f2_maint_note_parts as *const ::core::ffi::c_void,
        vac::maint_api::sift_f2_maint_step as *const ::core::ffi::c_void,
        vac::maint_api::sift_f2_request_tail_if_due as *const ::core::ffi::c_void,
        vac::maint_api::sift_f2_rescan_rel as *const ::core::ffi::c_void,
        vac::par_api::sift_vm_dirty_build as *const ::core::ffi::c_void,
        vac::par_api::sift_vm_dirty_capture as *const ::core::ffi::c_void,
        vac::run_api::sift_f2_fold_due as *const ::core::ffi::c_void,
        vac::run_api::sift_f2_vacuum_run as *const ::core::ffi::c_void,
        vac::run_api::sift_f2_vacuum_run_step as *const ::core::ffi::c_void,
    ]);
