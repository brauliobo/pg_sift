//! Direct Rust orchestration replacing `src/col/f2/preagg/{delta.c, merge.c, merge_subtract.c, contrib_patch.c}`.

pub(crate) use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_check_interrupts;

#[inline]
pub(crate) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
pub(crate) use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;

#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, desc.cast(), part_id) }
}
#[inline]
pub(crate) unsafe fn sift_part_in_memory(
    rel: *mut c_void,
    part_in: *const CPartIn,
    desc_out: *mut SiftPartDesc,
) -> *mut c_void {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_in_memory(
            rel,
            part_in.cast(),
            desc_out.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_part_write(rel: *mut c_void, part_in: *const CPartIn) -> SiftPartDesc {
    unsafe {
        crate::f2::preagg::pod_cast(crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_write(
            rel,
            part_in.cast(),
        ))
    }
}
use crate::f2::preagg::api::engine_v2::sift_preagg_dist_span_read;
use crate::f2::preagg::api::engine_v2::sift_preagg_gran_dist_read;
pub(super) use crate::f2::preagg::inline_compat::part_buf_append as sift_part_buf_append;
pub(super) use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
pub(super) use crate::f2::preagg::inline_compat::preagg_patch_points as sift_preagg_patch_points;
pub(super) use crate::f2::preagg::inline_compat::sift_host_stat_add as sift_stat_add;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_PER_FACT,
    SIFT_PDIM_DICT32, SIFT_PDIM_IMAGE32,
};
use sift_f2_preagg::wire::{
    SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{SiftPartBuf, SiftPartDesc, host_alloc_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran;

use super::super::corr::{SiftContribPatchInputC, sift_rs_preagg_contrib_patch_sections};
use super::super::delta::{
    SiftDeltaRowValsC, SiftPreaggReadsC, SiftStrCellC, sift_rs_preagg_v2_repatch_exec,
    sift_rs_preagg_v2_subtract_cols, sift_rs_preagg_v2_subtract_exec,
};
use super::super::derived_abi::SiftDerivedRecord;
use super::super::fresh::sift_rs_preagg_normalize_dim;
use super::super::merge::sift_rs_preagg_pack_subtracted_cells;
use super::super::ops::SiftPartDictC;
use super::super::plan::SiftPreaggPlan;
use super::super::soa_pack::sift_preagg_v2_assemble;
use super::super::v2_join::sift_preagg_v2_cells_fit;
use super::CPreaggDvPart;
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
pub(crate) use super::merge_parts::*;
use crate::f2d_storage_ffi::granule_codes_ffi::sift_granule_part_dict;

pub(super) const SIFT_PAG_AGG_CAP: u64 = 67_108_864;
pub(super) const SIFT_DICT_PART_MAX: u32 = 1 << 20;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_GLOBAL_MEMBER;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_PART_ID;
pub(super) use crate::f2::preagg::common::SIFT_DICT_KIND_STR;
pub(super) use crate::f2::preagg::common::SIFT_PAG_HAS_PACKED_DIST;
pub(super) use crate::f2::preagg::common::SIFT_PMEAS_F4;
pub(super) use crate::f2::preagg::common::SIFT_PMEAS_INT64;
pub(super) use crate::f2::preagg::common::SIFT_PREAGG_GRANULE;
pub(super) const SIFT_STAT_PREAGG_DICT_MERGE_VALUES: c_int = 33;

pub(super) use crate::f2::preagg::common::PgMcxtCallback;

#[repr(C)]
pub(super) struct MergeGuard {
    pub(super) cb: PgMcxtCallback,
    pub(super) rs: *mut c_void,
}

#[repr(C)]
pub(super) struct MergeIoCtx {
    pub(super) rel: *mut c_void,
    pub(super) gran: *const CPreaggGran,
}

unsafe extern "C" {

    pub(super) fn sift_granule_point_ints(
        v: *const c_void,
        col: c_int,
        rows: *const u16,
        n: u16,
        out: *mut i64,
        isnull: *mut bool,
    );
    pub(super) fn sift_granule_point_f8(
        v: *const c_void,
        col: c_int,
        rows: *const u16,
        n: u16,
        out: *mut f64,
        isnull: *mut bool,
    );
    pub(super) fn sift_granule_point_strs(
        v: *const c_void,
        col: c_int,
        rows: *const u16,
        n: u16,
        out: *mut SiftStrCellC,
    );

    fn pfree(ptr: *mut c_void);
}

pub(super) use crate::f2::preagg::common::MemoryContextDelete;
pub(super) use crate::f2::preagg::common::MemoryContextReset;
#[allow(dead_code, non_snake_case)]
#[inline]
pub(super) unsafe fn MemoryContextRegisterResetCallback(cx: *mut c_void, cb: *mut PgMcxtCallback) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::MemoryContextRegisterResetCallback(cx, cb.cast()) }
}
#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_part_dict_load(
    rel: *mut c_void,
    part: *const c_void,
    leaf: c_int,
    kind: c_int,
) -> *const SiftPartDictC {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_dict_load(rel, part, leaf, kind) }.cast()
}
#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_part_granule_dir(
    rel: *mut c_void,
    part: *const c_void,
) -> *const CSiftGranuleDesc {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut().cast()) }.cast()
}
#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_part_read_granule_into(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    want: *const bool,
    gd: *const CSiftGranuleDesc,
    dst: *mut c_void,
) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe {
        crate::f2::preagg::common::sift_part_read_granule_into(rel, part, g, want, gd.cast(), dst)
    }
}
pub(super) use crate::f2::preagg::common::sift_granule_chunk_len;
pub(super) use crate::f2::preagg::common::sift_granule_f8;
pub(super) use crate::f2::preagg::common::sift_granule_ints;
pub(super) use crate::f2::preagg::common::sift_manifest_new_gen;
#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_granule_strs(v: *const c_void, col: c_int, out: *mut SiftStrCellC) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_granule_strs(v, col, out.cast()) }
}
pub(super) use crate::f2::preagg::common::MemoryContextMemAllocated;

#[inline]
pub(super) unsafe fn sift_mem_allocset_create(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_preagg_sketch_read_try(
    ctx: *mut c_void,
    off: u32,
    len: u32,
    out_ptr: *mut *const u8,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_ptr = ptr::null();
        super::super::host_try::host_try_unit(err, || {
            let io = &*ctx.cast::<MergeIoCtx>();
            *out_ptr = sift_preagg_dist_span_read(
                io.rel,
                (*io.gran).pp.cast(),
                u64::from(off),
                u64::from(len),
            );
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_read_try(
    ctx: *mut c_void,
    dref: *const crate::f2_derived_compact_ffi::preagg_types::SiftPreaggDistRef,
    out_ptr: *mut *const u8,
    out_need_free: *mut bool,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_ptr = ptr::null();
        *out_need_free = ((*dref).mode & 0x80) == 0;
        super::super::host_try::host_try_unit(err, || {
            let io = &*ctx.cast::<MergeIoCtx>();
            *out_ptr = sift_preagg_gran_dist_read(io.rel, io.gran, dref);
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_pfree_cb(ptr_val: *mut c_void) {
    if !ptr_val.is_null() {
        // SAFETY: PG `pfree`.
        unsafe { pfree(ptr_val) };
    }
}

/* ---- 1. Delta subtraction & repatch replacing col/f2/preagg/delta.c ---- */

#[allow(clippy::too_many_arguments)]
unsafe fn read_elem_col(
    v: *const c_void,
    col: c_int,
    r: *const u32,
    n: u32,
    kind: u32,
    iout: *mut i64,
    fout: *mut f64,
    isnull: *mut bool,
    sout: *mut SiftStrCellC,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let clen = if n > 0 {
            sift_granule_chunk_len(v, col)
        } else {
            0
        };
        if clen < 0 {
            return false;
        }
        for i in 0..n {
            if *r.add(i as usize) >= clen as u32 {
                return false;
            }
        }
        if n == 0 {
            return true;
        }
        if n <= u32::from(u16::MAX) && *r.add((n - 1) as usize) <= u32::from(u16::MAX) {
            let r16 = host_alloc_bytes((n as usize) * size_of::<u16>(), false).cast::<u16>();
            for i in 0..n {
                *r16.add(i as usize) = *r.add(i as usize) as u16;
            }
            if kind == SIFT_CELL_INT {
                sift_granule_point_ints(v, col, r16, n as u16, iout, isnull);
            } else if kind == SIFT_CELL_F8 {
                sift_granule_point_f8(v, col, r16, n as u16, fout, isnull);
            } else {
                sift_granule_point_strs(v, col, r16, n as u16, sout);
            }
            sift_host_free(r16.cast());
            return true;
        }
        let cl = clen.max(1) as usize;
        if kind == SIFT_CELL_STR {
            let all =
                host_alloc_bytes(cl * size_of::<SiftStrCellC>(), false).cast::<SiftStrCellC>();
            sift_granule_strs(v, col, all);
            for i in 0..n {
                *sout.add(i as usize) = *all.add(*r.add(i as usize) as usize);
            }
            sift_host_free(all.cast());
        } else {
            let anull = host_alloc_bytes(cl, false).cast::<bool>();
            if kind == SIFT_CELL_INT {
                let all = host_alloc_bytes(cl * size_of::<i64>(), false).cast::<i64>();
                sift_granule_ints(v, col, all, anull);
                for i in 0..n {
                    let idx = *r.add(i as usize) as usize;
                    *iout.add(i as usize) = *all.add(idx);
                    *isnull.add(i as usize) = *anull.add(idx);
                }
                sift_host_free(all.cast());
            } else {
                let all = host_alloc_bytes(cl * size_of::<f64>(), false).cast::<f64>();
                sift_granule_f8(v, col, all, anull);
                for i in 0..n {
                    let idx = *r.add(i as usize) as usize;
                    *fout.add(i as usize) = *all.add(idx);
                    *isnull.add(i as usize) = *anull.add(idx);
                }
                sift_host_free(all.cast());
            }
            sift_host_free(anull.cast());
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn read_col_points(
    v: *const c_void,
    reads: *const SiftPreaggReadsC,
    leaf: c_int,
    is_elem: bool,
    rows: *const u16,
    nrows: u16,
    erows: *const u32,
    nerows: u32,
    kind: u32,
    iout: *mut i64,
    fout: *mut f64,
    isnull: *mut bool,
    sout: *mut SiftStrCellC,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let count = if is_elem { nerows } else { u32::from(nrows) };
        if count == 0 {
            return true;
        }
        if is_elem {
            return read_elem_col(v, leaf, erows, nerows, kind, iout, fout, isnull, sout);
        }
        if kind == SIFT_CELL_INT {
            sift_granule_point_ints(v, leaf, rows, nrows, iout, isnull);
        } else if kind == SIFT_CELL_F8 {
            sift_granule_point_f8(v, leaf, rows, nrows, fout, isnull);
        } else {
            sift_granule_point_strs(v, leaf, rows, nrows, sout);
        }
        let val_ptr = if kind == SIFT_CELL_INT {
            iout.cast::<c_void>()
        } else {
            fout.cast::<c_void>()
        };
        sift_preagg_patch_points(
            (*reads).prior_patch,
            leaf,
            rows,
            nrows,
            kind as u8,
            val_ptr,
            isnull,
            sout,
        )
    }
}

pub(super) struct PointReadCtx {
    pub(super) v: *const c_void,
    pub(super) reads: *const SiftPreaggReadsC,
    pub(super) rows: *const u16,
    pub(super) nrows: u16,
    pub(super) erows: *const u32,
    pub(super) nerows: u32,
}

pub(super) unsafe fn read_int_points(
    ctx: &PointReadCtx,
    leaf: c_int,
    is_elem: bool,
    cap: usize,
    iout: *mut *const i64,
    isnull: *mut *const bool,
) -> bool {
    // SAFETY: allocates integer + null buffers and reads point values.
    unsafe {
        let ib = host_alloc_bytes(cap * size_of::<i64>(), false).cast::<i64>();
        let nb = host_alloc_bytes(cap, false).cast::<bool>();
        *iout = ib;
        *isnull = nb;
        read_col_points(
            ctx.v,
            ctx.reads,
            leaf,
            is_elem,
            ctx.rows,
            ctx.nrows,
            ctx.erows,
            ctx.nerows,
            SIFT_CELL_INT,
            ib,
            ptr::null_mut(),
            nb,
            ptr::null_mut(),
        )
    }
}

/// Marks columns needed for V2 subtraction (`sift_preagg_v2_subtract_cols`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_preagg_v2_subtract_cols(
    cd: *const SiftPreaggCubeDesc,
    reads: *const SiftPreaggReadsC,
    want: *mut bool,
) {
    // SAFETY: `cd` and `reads` are valid.
    unsafe {
        let cdr = &*cd;
        let mut max_leaf: c_int = 0;
        for d in 0..(cdr.ndims as usize) {
            max_leaf = max_leaf.max(c_int::from(cdr.dim_leaf[d]) + 1);
        }
        for m in 0..(cdr.nmeasures as usize) {
            max_leaf = max_leaf.max(c_int::from(cdr.meas_leaf[m]) + 1);
        }
        for d in 0..(cdr.ndistinct as usize) {
            max_leaf = max_leaf.max(c_int::from(cdr.dist_leaf[d]) + 1);
        }
        if (cdr.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            max_leaf = max_leaf.max(c_int::from(cdr.enum_leaf) + 1);
        }
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_subtract_cols(cd, reads, want, max_leaf, eb)
        });
    }
}

/// Subtracts rows `rows[..nrows]` from preagg granule `gran` (`sift_preagg_v2_subtract`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_subtract(
    cd: *const SiftPreaggCubeDesc,
    gran: *mut CPreaggGran,
    v: *const c_void,
    rows: *const u16,
    nrows: u16,
    reads: *const SiftPreaggReadsC,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cdr = &*cd;
        let size = u64::from(cdr.cell_size());
        let elements = (cdr.flags & SIFT_PCUBE_ELEMENTS) != 0;
        if nrows != 0 && cdr.nsketches != 0 && (*reads).sketches {
            return false;
        }
        let old = sift_f2c_current_mem_ctx().cast::<c_void>();
        let scratch = sift_mem_allocset_create(old, c"sift preagg subtract".as_ptr());
        MemoryContextSwitchTo(scratch);
        let mut ok = false;
        'work: {
            let mut edim = [false; SIFT_PREAGG_MAX_DIMS];
            let mut emeas = [false; SIFT_PREAGG_MAX_MEAS];
            let mut edist = [false; SIFT_PREAGG_MAX_DIST];
            let mut eenum = false;
            let mut erows: *mut u32 = ptr::null_mut();
            let mut nerows = 0u32;
            let mut offsets: *const u32 = ptr::null();
            let mut offsets_len = 0u32;
            if elements && (cdr.ndims > 0 || cdr.nmeasures > 0) {
                if !super::exec_read::delta_elem_layout_exec(
                    cd,
                    v.cast(),
                    rows,
                    nrows,
                    edim.as_mut_ptr(),
                    emeas.as_mut_ptr(),
                    edist.as_mut_ptr(),
                    &mut eenum,
                    &mut erows,
                    &mut nerows,
                    &mut offsets,
                    &mut offsets_len,
                ) {
                    break 'work;
                }
            }
            let mut rv = MaybeUninit::<SiftDeltaRowValsC>::zeroed().assume_init();
            let ncells = (*gran).ncells;
            let work = host_alloc_bytes((u64::from(ncells.max(1)) * size) as usize, false);
            let mut patch_dist = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            if !read_rows(
                cd, v, rows, nrows, erows, nerows, &edim, &emeas, &edist, eenum, reads, &mut rv,
            ) {
                break 'work;
            }
            if ncells > 0 {
                ptr::copy_nonoverlapping(
                    (*gran).cells.cast::<u8>(),
                    work,
                    (u64::from(ncells) * size) as usize,
                );
            }
            let mut io = MergeIoCtx {
                rel: (*gran).rel,
                gran,
            };
            pg_rs_call((*gran).rel, |eb| {
                sift_rs_preagg_v2_subtract_exec(
                    cd,
                    work,
                    ncells,
                    (*gran).dist.len as u32,
                    &mut patch_dist,
                    &rv,
                    rows,
                    nrows,
                    nerows,
                    offsets,
                    offsets_len,
                    edim.as_ptr(),
                    emeas.as_ptr(),
                    edist.as_ptr(),
                    eenum,
                    reads,
                    Some(sift_preagg_dist_read_try),
                    Some(sift_preagg_pfree_cb),
                    (&raw mut io).cast(),
                    &mut ok,
                    eb,
                )
            });
            if ok {
                if patch_dist.len > 0 {
                    let prev = MemoryContextSwitchTo((*gran).cx);
                    sift_part_buf_append(
                        &raw mut (*gran).dist,
                        patch_dist.data.cast(),
                        patch_dist.len as usize,
                    );
                    MemoryContextSwitchTo(prev);
                }
                if ncells > 0 {
                    ptr::copy_nonoverlapping(
                        work,
                        (*gran).cells.cast::<u8>(),
                        (u64::from(ncells) * size) as usize,
                    );
                }
            }
        }
        if !(*reads).peak_bytes.is_null() {
            *(*reads).peak_bytes = MemoryContextMemAllocated(old, true);
        }
        MemoryContextSwitchTo(old);
        MemoryContextDelete(scratch);
        ok
    }
}

/// Repatches integer measure `m` in preagg granule `gran` (`sift_preagg_v2_repatch`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_repatch(
    cd: *const SiftPreaggCubeDesc,
    gran: *mut CPreaggGran,
    v: *const c_void,
    m: c_int,
    rows: *const u16,
    values: *const i64,
    isnull: *const bool,
    nrows: u16,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let cdr = &*cd;
        if cdr.nsketches != 0
            || cdr.meas_kind[m as usize] != SIFT_PMEAS_INT64
            || (cdr.flags & SIFT_PCUBE_PER_FACT) != 0
        {
            return false;
        }
        let size = u64::from(cdr.cell_size());
        let mut rv = MaybeUninit::<SiftDeltaRowValsC>::zeroed().assume_init();
        let ncells = (*gran).ncells;
        let work = host_alloc_bytes((u64::from(ncells.max(1)) * size) as usize, false);
        let edim = [false; SIFT_PREAGG_MAX_DIMS];
        let emeas = [false; SIFT_PREAGG_MAX_MEAS];
        let edist = [false; SIFT_PREAGG_MAX_DIST];
        let mut reads = MaybeUninit::<SiftPreaggReadsC>::zeroed().assume_init();
        reads.meas = 1u32 << (m as u32);
        if !read_rows(
            cd,
            v,
            rows,
            nrows,
            ptr::null(),
            0,
            &edim,
            &emeas,
            &edist,
            false,
            &reads,
            &mut rv,
        ) {
            return false;
        }
        if ncells > 0 {
            ptr::copy_nonoverlapping(
                (*gran).cells.cast::<u8>(),
                work,
                (u64::from(ncells) * size) as usize,
            );
        }
        let mut ok = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_v2_repatch_exec(
                cd, work, ncells, &rv, m, values, isnull, nrows, &mut ok, eb,
            )
        });
        if ok && ncells > 0 {
            ptr::copy_nonoverlapping(
                work,
                (*gran).cells.cast::<u8>(),
                (u64::from(ncells) * size) as usize,
            );
        }
        ok
    }
}

/* ---- 3. DV subtraction replacing col/f2/preagg/merge_subtract.c ---- */

#[inline]
fn cube_keeps_fact_lists(cd: &SiftPreaggCubeDesc) -> bool {
    (cd.flags & (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN)) != 0
}

/// Checks whether any cube in `plan` retains per-fact or element-enum lists (`sift_preagg_plan_keeps_fact_lists`).
///
/// # Safety
/// `plan` must be valid.
pub(crate) unsafe fn sift_preagg_plan_keeps_fact_lists(plan: *const SiftPreaggPlan) -> bool {
    // SAFETY: `plan` is valid.
    unsafe {
        for k in 0..((*plan).ncubes.max(0) as usize) {
            if cube_keeps_fact_lists(&(*plan).cube[k]) {
                return true;
            }
        }
        false
    }
}

/// Applies DV row-subtraction across `deltas[..ndeltas]` to `target` (`sift_preagg_dv_subtract_section`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_preagg_dv_subtract_section(
    index: *mut c_void,
    base_rel: *mut c_void,
    spec: *const c_void,
    target: *const SiftDerivedRecord,
    deltas: *const CPreaggDvPart,
    ndeltas: c_int,
    sec: *mut CSecInput,
    nsections: *mut c_int,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let outer = sift_f2c_current_mem_ctx().cast::<c_void>();
        let work_cx = sift_mem_allocset_create(outer, c"sift preagg dv subtract".as_ptr());
        let gran_cx = sift_mem_allocset_create(work_cx, c"sift preagg dv granule".as_ptr());
        MemoryContextSwitchTo(work_cx);
        let mut result = false;
        'cleanup: {
            let target_part = sift_part_open_desc(index, &(*target).part, SIFT_DERIVED_PART_ID);
            let pp = sift_preagg_part_open(index, target_part);
            if pp.is_null()
                || (*pp).hdr.ncubes < 1
                || (*pp).hdr.ncubes as usize > SIFT_PREAGG_MAX_CUBES
                || (*pp).hdr.ngranules != 1
            {
                break 'cleanup;
            }
            let ncubes = (*pp).hdr.ncubes as c_int;
            let ncu = ncubes as usize;
            let cd = host_alloc_bytes(ncu * size_of::<SiftPreaggCubeDesc>(), false)
                .cast::<SiftPreaggCubeDesc>();
            let cell_dicts = host_alloc_bytes(
                ncu * SIFT_PREAGG_MAX_DIMS * size_of::<*const SiftPartDictC>(),
                true,
            )
            .cast::<*const SiftPartDictC>();
            let grans =
                host_alloc_bytes(ncu * size_of::<CPreaggGran>(), true).cast::<CPreaggGran>();
            let reads = host_alloc_bytes(ncu * size_of::<SiftPreaggReadsC>(), true)
                .cast::<SiftPreaggReadsC>();
            let cells_buf =
                host_alloc_bytes(ncu * size_of::<SiftPartBuf>(), true).cast::<SiftPartBuf>();
            let mut dist_buf = SiftPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let first_data = host_alloc_bytes(ncu * 2 * size_of::<u32>(), true).cast::<u32>();
            let first_ptrs =
                host_alloc_bytes(ncu * size_of::<*mut u32>(), false).cast::<*mut u32>();
            let mut max_live = 0u32;

            for k in 0..ncu {
                let dicts = cell_dicts.add(k * SIFT_PREAGG_MAX_DIMS);
                *cd.add(k) = (*pp).cube[k];
                *first_ptrs.add(k) = first_data.add(k * 2);
                let ck = &*cd.add(k);
                if ck.nsketches != 0 || cube_keeps_fact_lists(ck) {
                    break 'cleanup;
                }
                for d in 0..(ck.ndims as usize) {
                    if ck.dim_kind[d] == SIFT_PDIM_IMAGE32 {
                        break 'cleanup;
                    }
                    if ck.dim_kind[d] == SIFT_PDIM_DICT32 {
                        let pd = sift_part_dict_load(
                            index,
                            target_part,
                            c_int::from(ck.dim_leaf[d]),
                            SIFT_DICT_KIND_STR,
                        );
                        *dicts.add(d) = pd;
                        if pd.is_null() {
                            break 'cleanup;
                        }
                    }
                }
                sift_preagg_gran_read(index, pp, k as c_int, 0, grans.add(k));
                if (*grans.add(k)).ncells == 0 {
                    break 'cleanup;
                }
                let m_mask = if ck.nmeasures >= 32 {
                    u32::MAX
                } else {
                    (1u32 << ck.nmeasures) - 1
                };
                let d_mask = if ck.ndistinct >= 32 {
                    u32::MAX
                } else {
                    (1u32 << ck.ndistinct) - 1
                };
                let mut fsum = 0u32;
                for m in 0..(ck.nmeasures as usize) {
                    if ck.meas_kind[m] >= SIFT_PMEAS_F4 {
                        fsum |= 1u32 << (m as u32);
                    }
                }
                let r = &mut *reads.add(k);
                r.meas = m_mask;
                r.minmax = m_mask;
                r.dist = d_mask;
                r.float_sum = fsum;
                r.cell_dict = dicts.cast();
            }

            let group_leaf = if !spec.is_null() {
                (*spec.cast::<super::abi::CPreaggIndexSpec>()).group_leaf
            } else {
                -1
            };
            for i in 0..(ndeltas.max(0) as usize) {
                let dp = &*deltas.add(i);
                let bpart = sift_part_open_desc(base_rel, &dp.desc, dp.part_id);
                let bdir = sift_part_granule_dir(base_rel, bpart);
                let bcols = if !bpart.is_null() {
                    c_int::from((*bpart.cast::<super::abi::CPart>()).hdr.ncols)
                } else {
                    0
                };
                let want = host_alloc_bytes(bcols.max(1) as usize, true).cast::<bool>();
                for k in 0..ncu {
                    sift_preagg_v2_subtract_cols(cd.add(k), reads.add(k), want);
                    if ((*cd.add(k)).flags & SIFT_PCUBE_ELEMENTS) != 0
                        && group_leaf >= 0
                        && group_leaf < bcols
                    {
                        *want.add(group_leaf as usize) = true;
                    }
                }
                for gi in 0..(dp.ngrans.max(0) as usize) {
                    let gr = &*dp.grans.add(gi);
                    if gr.nrows == 0 {
                        continue;
                    }
                    MemoryContextSwitchTo(gran_cx);
                    let ok = super::exec_read::gran_open_and_subtract_exec(
                        base_rel,
                        bpart.cast(),
                        bdir.add(gr.granule as usize),
                        gr.granule,
                        want,
                        cd,
                        grans,
                        reads.cast(),
                        ncubes,
                        gr.rows,
                        gr.nrows,
                    );
                    MemoryContextSwitchTo(work_cx);
                    MemoryContextReset(gran_cx);
                    if !ok {
                        break 'cleanup;
                    }
                }
            }

            for k in 0..ncu {
                let mut io = MergeIoCtx {
                    rel: index,
                    gran: grans.add(k),
                };
                let mut nlive = 0u32;
                let mut ok = false;
                pg_rs_call(index, |eb| {
                    sift_rs_preagg_pack_subtracted_cells(
                        cd.add(k),
                        (*grans.add(k)).cells.cast(),
                        (*grans.add(k)).ncells,
                        sift_preagg_dist_read_try,
                        sift_preagg_pfree_cb,
                        (&raw mut io).cast(),
                        cells_buf.add(k),
                        &mut dist_buf,
                        &mut nlive,
                        &mut ok,
                        eb,
                    )
                });
                if !ok {
                    break 'cleanup;
                }
                *first_data.add(k * 2 + 1) = nlive;
                if nlive > max_live {
                    max_live = nlive;
                }
            }
            if !sift_preagg_v2_cells_fit(ncubes, cd, 1, cells_buf, &dist_buf, u64::from(max_live)) {
                break 'cleanup;
            }
            MemoryContextSwitchTo(outer);
            *sec.add(0) = CSecInput::default();
            (*sec.add(0)).tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
            (*sec.add(0)).data = sift_preagg_v2_assemble(
                ncubes,
                cd,
                ptr::null(),
                1,
                (*pp).hdr.flags,
                first_ptrs,
                cells_buf,
                &dist_buf,
                &raw mut (*sec.add(0)).len,
            );
            *nsections = 1;
            if !sift_part_section(
                target_part,
                sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
            )
            .is_null()
            {
                let mut dlen = 0u64;
                let ddata = sift_part_read_section(
                    index,
                    target_part,
                    sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                    &mut dlen,
                );
                if !ddata.is_null() && dlen > 0 {
                    *sec.add(1) = CSecInput::default();
                    (*sec.add(1)).tag = sift_f2_wire::tags::SiftSectionTag::SecDicts as u16;
                    (*sec.add(1)).data = ddata;
                    (*sec.add(1)).len = dlen;
                    *nsections = 2;
                }
            }
            result = true;
        }
        MemoryContextSwitchTo(outer);
        MemoryContextDelete(work_cx);
        let _ = sift_part_read_granule_into;
        result
    }
}

mod patch;
pub(crate) use patch::*;
