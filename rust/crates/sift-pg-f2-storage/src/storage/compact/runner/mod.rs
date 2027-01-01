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
    CExtent, CGranuleDesc, CPartHeaderData, INVALID_BLOCK_NUMBER, SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_UNFROZEN,
    pg_alloc, sift_f2d_part_section,
};
use crate::f2::storage::abi::structs::{CSiftCompactIn, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{invalid_err, oom_err};
use crate::f2::storage::root::entry::{sift_f2_spec_key_sig, sift_rs_f2_part_key_sig};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{
    SIFT_PART_EXT_KEY_MARKS, SIFT_PART_FLAG_TIME_COLD, SIFT_PART_FLAG_TIME_HOT, SIFT_PART_FLAG_UNKEYED,
};
use sift_pg_base::pg::frame::pg_result_out;

use crate::f2::storage::abi::consts::{SIFT_PAG_BUDGET_SLACK, SIFT_PARTITION_MERGE_BYTES};
const SIFT_JOIN_MICRO_GRAN_DIV: u64 = 8;
use crate::f2::consts::{SEC_DERIVED_LIST, SEC_KLL, SEC_PREAGG};
pub use pg_try::CSiftCompactDead as CCompactDead;
const _: () = assert!(core::mem::size_of::<CCompactDead>() == 40);
use crate::f2::storage::build::compact_hooks::{
    sift_f2d_compact_adopt_dicts_try, sift_f2d_compact_dv_walk_bits_try, sift_f2d_compact_open_input_raw_try,
    sift_f2d_compact_ranges_begin_try, sift_f2d_compact_ranges_end, sift_f2d_compact_ranges_overlap_try,
    sift_f2d_compact_release_outputs_quiet, sift_f2d_compact_release_outputs_try,
};
use crate::f2::storage::build::delta_hooks::{
    sift_f2d_compact_join_outputs_try, sift_f2d_compact_join_scratch_try, sift_f2d_parts_joinable_try,
};
use crate::f2::storage::build::hooks::sift_f2d_granule_rows;

use crate::f2::storage::build::pruning_hooks::sift_f2d_compact_release_part_try;
use crate::f2::storage::root::stor::{
    sift_f2d_compact_merge_neighbours_try, sift_f2d_compact_read_one_input_try, sift_f2d_spool_read_desc_try,
};
pub(crate) unsafe fn sift_compact_bits_of(
    rel: &HostRel,
    dr: &CSiftPartDesc,
    grows: &[u16],
    hc: &mut crate::host::CXidHorizonCache,
) -> Result<CCompactDead, sift_host::SiftError> {
    unsafe {
        let mut dead = CCompactDead::default();
        if dr.dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(dead);
        }
        let (flags, dv_max_xid) = (dr.flags, dr.dv_max_xid);
        let horizon = hc.horizon.value;
        let sealed = (flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0 && dv_max_xid < horizon;
        let ng = grows.len().max(1);
        let ptr_bytes = ng * core::mem::size_of::<*mut u64>();
        let all = pg_alloc(None, ptr_bytes, true).cast::<*mut u64>();
        if all.is_null() {
            return Err(oom_err());
        }
        let (settled, committed) = if sealed {
            (all, all)
        } else {
            let s = pg_alloc(None, ptr_bytes, true).cast::<*mut u64>();
            let c = pg_alloc(None, ptr_bytes, true).cast::<*mut u64>();
            if s.is_null() || c.is_null() {
                return Err(oom_err());
            }
            (s, c)
        };
        dead.all = all;
        dead.settled = settled;
        dead.committed = committed;
        if sealed {
            dead.stripped = dv_max_xid;
        }
        sift_f2d_compact_dv_walk_bits_try(
            rel.as_ptr(),
            ptr::from_ref(dr).cast(),
            grows.len() as u32,
            grows.as_ptr(),
            ptr::from_mut(hc).cast(),
            sealed,
            &mut dead,
        )?;
        Ok(dead)
    }
}
/* ---- 3. compact/ranges.c ---- */
pub(crate) unsafe fn sift_compact_ranges_begin(
    rel: &HostRel,
    part_id: u32,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    parts: &[CSiftPartDesc],
) -> *mut c_void {
    unsafe {
        pg_result_out(rel.as_ptr(), ptr::null_mut(), |out| {
            sift_f2d_compact_ranges_begin_try(
                rel.as_ptr(),
                part_id,
                spec,
                parts.as_ptr().cast(),
                parts.len() as c_int,
                out,
            )
        })
    }
}
pub unsafe fn sift_compact_ranges_end(ranges: *mut c_void) {
    if !ranges.is_null() {
        unsafe { sift_f2d_compact_ranges_end(ranges.cast()) };
    }
}
pub(crate) unsafe fn sift_rs_compact_ranges_overlap(
    ranges: *mut c_void,
    a: *const c_void,
    b: *const c_void,
    pruning: bool,
    out_ov: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2d_compact_ranges_overlap_try(ranges.cast(), a.cast(), b.cast(), pruning, out_ov) }?;
    let _ = SIFT_PART_EXT_KEY_MARKS;
    Ok(())
}
/* ---- 4. compact/inputs.c ---- */

pub(crate) enum InputSource<'a> {
    Manifest(&'a [CSiftPartDesc], &'a [u64]),
    Spool(*mut c_void, c_int),
}

pub(crate) unsafe fn sift_compact_read_inputs(
    rel: &HostRel,
    part_id: u64,
    source: InputSource<'_>,
    hc: &mut crate::host::CXidHorizonCache,
) -> Result<*mut CSiftCompactIn, sift_host::SiftError> {
    let n = match source {
        InputSource::Manifest(_, gens) => gens.len(),
        InputSource::Spool(_, n) => n.max(0) as usize,
    };
    if n == 0 {
        return Err(invalid_err(format!(
            "sift: a compaction of partition {part_id} needs at least one part generation"
        )));
    }
    unsafe {
        let ins = pg_alloc(None, n * size_of::<CSiftCompactIn>(), true).cast::<CSiftCompactIn>();
        if ins.is_null() {
            return Err(oom_err());
        }
        let inputs = sift_pg_base::guard::opt_slice_mut(ins, n);
        match source {
            InputSource::Manifest(parts, gens) => {
                let mut by_gen: Vec<_> = parts.iter().collect();
                sift_host::sort::sort_unstable_by_key(&mut by_gen, |d| d.part_gen);
                for (dst, &want) in inputs.iter_mut().zip(gens) {
                    let pos = by_gen.binary_search_by_key(&want, |d| d.part_gen).map_err(|_| {
                        sift_host::SiftError::host_propagate(format!(
                            "sift: partition {part_id} has no part of generation {want}"
                        ))
                    })?;
                    dst.d = *by_gen[pos];
                }
            }
            InputSource::Spool(source, _) => {
                for dst in inputs.iter_mut() {
                    sift_f2d_spool_read_desc_try(&*source.cast(), &mut dst.d)?;
                }
            }
        }
        for dst in inputs {
            sift_f2d_compact_read_one_input_try(rel, part_id, hc, dst)?;
        }
        Ok(ins)
    }
}
pub mod part_io;
pub use crate::storage::compact::runner::part_io::*;

pub fn lookup_dict_budget(mem: &sift_pg_base::abi::engine::CMemTracker) -> u64 {
    (mem.budget / 4) as u64
}

pub fn output_row_cap(budget: usize, row_limit: i32) -> i32 {
    row_limit.min((budget / 64).clamp(1024, i32::MAX as usize) as i32)
}
