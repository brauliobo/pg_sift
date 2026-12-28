pub(crate) use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_open_desc};
pub(crate) use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
pub(crate) use crate::host::sift_part_read_section;
use sift_abi::handles::SiftPart;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub(crate) unsafe fn sift_part_in_memory(
    rel: *mut sift_abi::HostRel,
    part_in: *const CPartIn,
    desc_out: *mut SiftPartDesc,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { crate::host::sift_part_in_memory(rel, part_in, desc_out.cast()) }
}
use super::super::corr::{SiftContribPatchInputC, sift_rs_preagg_contrib_patch_sections};
use super::super::delta::{
    SiftDeltaRowValsC, SiftPreaggReadsC, SiftRsPreaggV2RepatchExecArgs,
    SiftRsPreaggV2SubtractExecArgs, SiftStrCellC, sift_rs_preagg_v2_repatch_exec,
    sift_rs_preagg_v2_subtract_cols, sift_rs_preagg_v2_subtract_exec,
};
use super::super::fresh::sift_rs_preagg_normalize_dim;
use super::super::merge::{
    SiftRsPreaggPackSubtractedCellsArgs, sift_rs_preagg_pack_subtracted_cells,
};
use super::super::ops::SiftPartDictC;
use super::super::plan::SiftPreaggPlan;
use super::super::soa_pack::sift_preagg_v2_assemble;
use super::super::v2_join::sift_preagg_v2_cells_fit;
use super::CPreaggDvPart;
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
pub use super::merge_parts::*;
use crate::c::sift_host_free;
pub(super) use crate::f2::consts::{SIFT_DICT_PART_MAX, SIFT_PAG_AGG_CAP};
pub(crate) use crate::f2::preagg::api::build_idx::sift_part_write;
use crate::f2::preagg::api::engine_v2::{sift_preagg_dist_span_read, sift_preagg_gran_dist_read};
pub(super) use crate::f2::preagg::common::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_PART_ID, SIFT_DICT_KIND_STR, SIFT_PAG_HAS_PACKED_DIST,
    SIFT_PMEAS_F4, SIFT_PMEAS_INT64, SIFT_PREAGG_GRANULE,
};
pub(super) use crate::f2::preagg::part::{
    PreaggPatchPointsArgs, part_buf_append as sift_part_buf_append,
    pg_memctx_switch as MemoryContextSwitchTo, preagg_patch_points as sift_preagg_patch_points,
    sift_host_stat_add as sift_stat_add,
};
use crate::host::{host_alloc_bytes, sift_granule_part_dict, sift_part_section};
use crate::preagg::derived::abi::SiftDerivedRecord;
use crate::shared::{
    CPartIn, CPreaggGran, CSecInput, SiftPartBuf, SiftPartDesc, SiftPreaggCubeDesc,
};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_PER_FACT,
    SIFT_PDIM_DICT32, SIFT_PDIM_IMAGE32,
};
use sift_f2_preagg::wire::{
    SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
};
pub(super) const SIFT_STAT_PREAGG_DICT_MERGE_VALUES: c_int = 33;
pub(super) use crate::f2::preagg::common::PgMcxtCallback;
#[repr(C)]
pub(super) struct MergeGuard {
    pub(super) cb: PgMcxtCallback,
    pub(super) rs: *mut c_void,
}
#[repr(C)]
pub(super) struct MergeIoCtx {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) gran: *const CPreaggGran,
}
pub(super) use crate::host::{sift_granule_point_f8, sift_granule_point_ints};
use crate::pg::externs::pfree;
#[inline]
pub(super) unsafe fn sift_granule_point_strs(
    v: *const sift_pg_col::host::types::CGranuleView,
    col: c_int,
    rows: *const u16,
    n: u16,
    out: *mut SiftStrCellC,
) {
    unsafe { crate::host::sift_granule_point_strs(v, col, rows, n, out.cast()) };
}
pub(super) use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
#[inline]
pub(super) unsafe fn register_reset_callback(
    cx: *mut sift_abi::HostMemCtx,
    cb: *mut PgMcxtCallback,
) {
    unsafe { crate::f2::preagg::common::MemoryContextRegisterResetCallback(cx, cb.cast()) }
}
pub(super) use crate::f2::preagg::api::build_read::sift_part_dict_load;
#[inline]
pub(super) unsafe fn sift_part_granule_dir(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *const CSiftGranuleDesc {
    unsafe { crate::f2::preagg::common::sift_part_granule_dir(rel, part.cast_mut()) }.cast()
}
#[inline]
pub(super) unsafe fn sift_part_read_granule_into(
    rel: *mut sift_abi::HostRel,
    part: *const SiftPart,
    g: u32,
    want: *const bool,
    gd: *const CSiftGranuleDesc,
    dst: *mut core::ffi::c_char,
) {
    unsafe {
        crate::f2::preagg::common::sift_part_read_granule_into(
            rel,
            part.cast(),
            g,
            want,
            gd.cast(),
            dst,
        )
    }
}
pub(super) use crate::f2::preagg::common::{
    sift_granule_chunk_len, sift_granule_f8, sift_granule_ints, sift_manifest_new_gen,
};
#[inline]
pub(super) unsafe fn sift_granule_strs(
    v: *const sift_pg_col::host::types::CGranuleView,
    col: c_int,
    out: *mut SiftStrCellC,
) {
    unsafe { crate::f2::preagg::common::sift_granule_strs(v, col, out.cast()) }
}
pub(super) use crate::f2::preagg::common::MemoryContextMemAllocated;
pub(crate) use crate::host::sift_mem_allocset_create;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_preagg_sketch_read_try(
    ctx: *mut c_void,
    off: u32,
    len: u32,
    out_ptr: *mut *const u8,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe {
        *out_ptr = ptr::null();
        sift_pg_f2_storage::host::host_try_unit(&mut *err, || {
            let io = &*ctx.cast::<MergeIoCtx>();
            *out_ptr =
                sift_preagg_dist_span_read(io.rel, (*io.gran).pp, u64::from(off), u64::from(len));
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_read_try(
    ctx: *mut c_void,
    dref: *const crate::shared::SiftPreaggDistRef,
    out_ptr: *mut *const u8,
    out_need_free: *mut bool,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe {
        *out_ptr = ptr::null();
        *out_need_free = ((*dref).mode & 0x80) == 0;
        sift_pg_f2_storage::host::host_try_unit(&mut *err, || {
            let io = &*ctx.cast::<MergeIoCtx>();
            *out_ptr = sift_preagg_gran_dist_read(io.rel, io.gran, dref);
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_pfree_cb(ptr_val: *mut c_void) {
    if !ptr_val.is_null() {
        unsafe { pfree(ptr_val.cast()) };
    }
}
/* ---- 1. Delta subtraction & repatch replacing col/f2/preagg/delta.c ---- */
unsafe fn gather_rows<T: Copy>(rows: &[u32], src: *const T, len: usize, dst: *mut T) {
    let values = unsafe { core::slice::from_raw_parts(src.cast::<MaybeUninit<T>>(), len) };
    let output =
        unsafe { core::slice::from_raw_parts_mut(dst.cast::<MaybeUninit<T>>(), rows.len()) };
    for (slot, &row) in output.iter_mut().zip(rows) {
        *slot = values[row as usize];
    }
}
struct ReadElemColArgs<'a0> {
    v: *const sift_pg_col::host::types::CGranuleView,
    col: c_int,
    rows: &'a0 [u32],
    kind: u32,
    iout: *mut i64,
    fout: *mut f64,
    isnull: *mut bool,
    sout: *mut SiftStrCellC,
}
unsafe fn read_elem_col(
    ReadElemColArgs {
        v,
        col,
        rows,
        kind,
        iout,
        fout,
        isnull,
        sout,
    }: ReadElemColArgs<'_>,
) -> bool {
    unsafe {
        let Some(&last) = rows.last() else {
            return true;
        };
        let clen = sift_granule_chunk_len(v, col);
        if clen < 0 || rows.iter().any(|&row| row >= clen as u32) {
            return false;
        }
        let n = rows.len();
        if n <= u16::MAX as usize && last <= u32::from(u16::MAX) {
            let r16 = host_alloc_bytes(n * size_of::<u16>(), false).cast::<u16>();
            let out = core::slice::from_raw_parts_mut(r16.cast::<MaybeUninit<u16>>(), n);
            for (dst, &row) in out.iter_mut().zip(rows) {
                dst.write(row as u16);
            }
            if kind == SIFT_CELL_INT {
                sift_granule_point_ints(v, col, r16, n as u16, iout, isnull);
            } else if kind == SIFT_CELL_F8 {
                sift_granule_point_f8(v, col, r16, n as u16, fout, isnull);
            } else {
                sift_granule_point_strs(v, col, r16, n as u16, sout);
            }
            sift_host_free(r16);
            return true;
        }
        let cl = clen as usize;
        if kind == SIFT_CELL_STR {
            let all =
                host_alloc_bytes(cl * size_of::<SiftStrCellC>(), false).cast::<SiftStrCellC>();
            sift_granule_strs(v, col, all);
            gather_rows(rows, all, cl, sout);
            sift_host_free(all);
        } else {
            let anull = host_alloc_bytes(cl, false).cast::<bool>();
            if kind == SIFT_CELL_INT {
                let all = host_alloc_bytes(cl * size_of::<i64>(), false).cast::<i64>();
                sift_granule_ints(v, col, all, anull);
                gather_rows(rows, all, cl, iout);
                sift_host_free(all);
            } else {
                let all = host_alloc_bytes(cl * size_of::<f64>(), false).cast::<f64>();
                sift_granule_f8(v, col, all, anull);
                gather_rows(rows, all, cl, fout);
                sift_host_free(all);
            }
            gather_rows(rows, anull, cl, isnull);
            sift_host_free(anull);
        }
        true
    }
}
pub(crate) struct ReadColPointsArgs {
    pub(crate) v: *const sift_pg_col::host::types::CGranuleView,
    pub(crate) reads: *const SiftPreaggReadsC,
    pub(crate) leaf: c_int,
    pub(crate) is_elem: bool,
    pub(crate) rows: *const u16,
    pub(crate) nrows: u16,
    pub(crate) erows: *const u32,
    pub(crate) nerows: u32,
    pub(crate) kind: u32,
    pub(crate) iout: *mut i64,
    pub(crate) fout: *mut f64,
    pub(crate) isnull: *mut bool,
    pub(crate) sout: *mut SiftStrCellC,
}
unsafe fn read_col_points(
    ReadColPointsArgs {
        v,
        reads,
        leaf,
        is_elem,
        rows,
        nrows,
        erows,
        nerows,
        kind,
        iout,
        fout,
        isnull,
        sout,
    }: ReadColPointsArgs,
) -> bool {
    unsafe {
        let count = if is_elem { nerows } else { u32::from(nrows) };
        if count == 0 {
            return true;
        }
        if is_elem {
            return read_elem_col(ReadElemColArgs {
                v,
                col: leaf,
                rows: core::slice::from_raw_parts(erows, nerows as usize),
                kind,
                iout,
                fout,
                isnull,
                sout,
            });
        }
        if kind == SIFT_CELL_INT {
            sift_granule_point_ints(v, leaf, rows, nrows, iout, isnull);
        } else if kind == SIFT_CELL_F8 {
            sift_granule_point_f8(v, leaf, rows, nrows, fout, isnull);
        } else {
            sift_granule_point_strs(v, leaf, rows, nrows, sout);
        }
        let val_ptr = if kind == SIFT_CELL_INT {
            iout.cast()
        } else {
            fout.cast()
        };
        sift_preagg_patch_points(PreaggPatchPointsArgs {
            gm: (*reads).prior_patch,
            leaf,
            rows,
            n: nrows,
            want: kind as u8,
            vals: val_ptr,
            nulls: isnull,
            strs: sout,
        })
    }
}
pub(super) struct PointReadCtx {
    pub(super) v: *const sift_pg_col::host::types::CGranuleView,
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
    unsafe {
        let ib = host_alloc_bytes(cap * size_of::<i64>(), false).cast::<i64>();
        let nb = host_alloc_bytes(cap, false).cast::<bool>();
        *iout = ib;
        *isnull = nb;
        read_col_points(ReadColPointsArgs {
            v: ctx.v,
            reads: ctx.reads,
            leaf,
            is_elem,
            rows: ctx.rows,
            nrows: ctx.nrows,
            erows: ctx.erows,
            nerows: ctx.nerows,
            kind: SIFT_CELL_INT,
            iout: ib,
            fout: ptr::null_mut(),
            isnull: nb,
            sout: ptr::null_mut(),
        })
    }
}
pub(crate) unsafe fn sift_preagg_v2_subtract_cols(
    cd: *const SiftPreaggCubeDesc,
    reads: *const SiftPreaggReadsC,
    want: *mut bool,
) {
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
        pg_global::result(|| {
            sift_rs_preagg_v2_subtract_cols(
                cd,
                reads,
                opt_slice_mut(want, max_leaf.max(0) as usize),
            )
        });
    }
}
pub unsafe extern "C" fn sift_preagg_v2_subtract(
    cd: *const SiftPreaggCubeDesc,
    gran: *mut CPreaggGran,
    v: *const sift_pg_col::host::types::CGranuleView,
    rows: *const u16,
    nrows: u16,
    reads: *const SiftPreaggReadsC,
) -> bool {
    unsafe {
        let cdr = &*cd;
        let size = cdr.cell_size() as u64;
        let elements = (cdr.flags & SIFT_PCUBE_ELEMENTS) != 0;
        if nrows != 0 && cdr.nsketches != 0 && (*reads).sketches {
            return false;
        }
        let old = sift_f2c_current_mem_ctx().cast::<u8>();
        let scratch = sift_mem_allocset_create(old.cast(), c"sift preagg subtract".as_ptr());
        MemoryContextSwitchTo(scratch.cast());
        let mut ok = false;
        'work: {
            let mut edim = [false; SIFT_PREAGG_MAX_DIMS];
            let mut emeas = [false; SIFT_PREAGG_MAX_MEAS];
            let mut edist = [false; SIFT_PREAGG_MAX_DIST];
            let (mut eenum, mut erows, mut nerows) = (false, ptr::null_mut(), 0u32);
            let (mut offsets, mut offsets_len) = (ptr::null(), 0u32);
            if elements && (cdr.ndims > 0 || cdr.nmeasures > 0) {
                if !super::exec_read::delta_elem_layout_exec(
                    super::exec_read::DeltaElemLayoutExecArgs {
                        cd,
                        v,
                        rows,
                        nrows,
                        edim: edim.as_mut_ptr(),
                        emeas: emeas.as_mut_ptr(),
                        edist: edist.as_mut_ptr(),
                        eenum: &mut eenum,
                        erows_out: &mut erows,
                        nerows_out: &mut nerows,
                        offsets_out: &mut offsets,
                        offsets_len_out: &mut offsets_len,
                    },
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
            if !read_rows(ReadRowsArgs {
                cd,
                v,
                rows,
                nrows,
                erows,
                nerows,
                edim: &edim,
                emeas: &emeas,
                edist: &edist,
                eenum,
                reads,
                rv: &mut rv,
            }) {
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
            crate::pg_result((*gran).rel, || {
                sift_rs_preagg_v2_subtract_exec(SiftRsPreaggV2SubtractExecArgs {
                    cd: &*cd,
                    cells_raw: work,
                    ncells,
                    dist_base: (*gran).dist.len as u32,
                    out_patch_dist: &mut patch_dist,
                    rv_c: &rv,
                    rows,
                    nrows,
                    nerows,
                    elem_offsets: offsets,
                    elem_offsets_len: offsets_len,
                    edim: edim.as_ptr(),
                    emeas: emeas.as_ptr(),
                    edist: edist.as_ptr(),
                    eenum,
                    reads,
                    dist_read: Some(sift_preagg_dist_read_try),
                    dist_free: Some(sift_preagg_pfree_cb),
                    dist_ctx: (&raw mut io).cast(),
                    out_ok: &mut ok,
                })
            });
            if ok {
                if patch_dist.len > 0 {
                    let prev = MemoryContextSwitchTo((*gran).cx.cast());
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
            *(*reads).peak_bytes = MemoryContextMemAllocated(old.cast(), true);
        }
        MemoryContextSwitchTo(old.cast());
        MemoryContextDelete(scratch.cast());
        ok
    }
}
pub unsafe extern "C" fn sift_preagg_v2_repatch(
    cd: *const SiftPreaggCubeDesc,
    gran: *mut CPreaggGran,
    v: *const sift_pg_col::host::types::CGranuleView,
    m: c_int,
    rows: *const u16,
    values: *const i64,
    isnull: *const bool,
    nrows: u16,
) -> bool {
    unsafe {
        let cdr = &*cd;
        if cdr.nsketches != 0
            || cdr.meas_kind[m as usize] != SIFT_PMEAS_INT64
            || (cdr.flags & SIFT_PCUBE_PER_FACT) != 0
        {
            return false;
        }
        let size = cdr.cell_size() as u64;
        let mut rv = MaybeUninit::<SiftDeltaRowValsC>::zeroed().assume_init();
        let ncells = (*gran).ncells;
        let work = host_alloc_bytes((u64::from(ncells.max(1)) * size) as usize, false);
        let edim = [false; SIFT_PREAGG_MAX_DIMS];
        let emeas = [false; SIFT_PREAGG_MAX_MEAS];
        let edist = [false; SIFT_PREAGG_MAX_DIST];
        let mut reads = SiftPreaggReadsC::default();
        reads.meas = 1u32 << (m as u32);
        if !read_rows(ReadRowsArgs {
            cd,
            v,
            rows,
            nrows,
            erows: ptr::null(),
            nerows: 0,
            edim: &edim,
            emeas: &emeas,
            edist: &edist,
            eenum: false,
            reads: &reads,
            rv: &mut rv,
        }) {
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
        pg_global::result(|| {
            sift_rs_preagg_v2_repatch_exec(SiftRsPreaggV2RepatchExecArgs {
                cd: &*cd,
                cells_raw: work,
                ncells,
                rv_c: &rv,
                m,
                values,
                isnull,
                nrows,
                out_ok: &mut ok,
            })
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
pub(crate) fn sift_preagg_plan_keeps_fact_lists(plan: &SiftPreaggPlan) -> bool {
    for k in 0..((*plan).ncubes.max(0) as usize) {
        if cube_keeps_fact_lists(&(*plan).cube[k]) {
            return true;
        }
    }
    false
}
pub(crate) struct SiftPreaggDvSubtractSectionArgs<'a0> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base_rel: *mut sift_abi::HostRel,
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) target: *const SiftDerivedRecord,
    pub(crate) deltas: *const CPreaggDvPart,
    pub(crate) ndeltas: c_int,
    pub(crate) sec: *mut CSecInput,
    pub(crate) nsections: &'a0 mut c_int,
}
pub(crate) unsafe fn sift_preagg_dv_subtract_section(
    SiftPreaggDvSubtractSectionArgs {
        index,
        base_rel,
        spec,
        target,
        deltas,
        ndeltas,
        sec,
        nsections,
    }: SiftPreaggDvSubtractSectionArgs<'_>,
) -> bool {
    unsafe {
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let work_cx = sift_mem_allocset_create(outer.cast(), c"sift preagg dv subtract".as_ptr());
        let gran_cx = sift_mem_allocset_create(work_cx.cast(), c"sift preagg dv granule".as_ptr());
        MemoryContextSwitchTo(work_cx.cast());
        let result = (|| {
            let target_part = sift_part_open_desc(index, &(*target).part, SIFT_DERIVED_PART_ID);
            let pp = sift_preagg_part_open(index, target_part);
            if pp.is_null()
                || (*pp).hdr.ncubes < 1
                || (*pp).hdr.ncubes as usize > SIFT_PREAGG_MAX_CUBES
                || (*pp).hdr.ngranules != 1
            {
                return false;
            }
            let ncubes = i32::from((*pp).hdr.ncubes);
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
                    return false;
                }
                for d in 0..(ck.ndims as usize) {
                    if ck.dim_kind[d] == SIFT_PDIM_IMAGE32 {
                        return false;
                    }
                    if ck.dim_kind[d] == SIFT_PDIM_DICT32 {
                        let pd = sift_part_dict_load(
                            index,
                            target_part,
                            c_int::from(ck.dim_leaf[d]),
                            SIFT_DICT_KIND_STR as i32,
                        );
                        *dicts.add(d) = pd;
                        if pd.is_null() {
                            return false;
                        }
                    }
                }
                sift_preagg_gran_read(index, pp, k as c_int, 0, grans.add(k));
                if (*grans.add(k)).ncells == 0 {
                    return false;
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
                r.cell_dict = dicts;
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
                    MemoryContextSwitchTo(gran_cx.cast());
                    let ok = super::exec_read::gran_open_and_subtract_exec(
                        super::exec_read::GranOpenAndSubtractExecArgs {
                            base_rel,
                            bpart: bpart.cast(),
                            gd: bdir.add(gr.granule as usize),
                            g: gr.granule,
                            want,
                            cd,
                            grans,
                            reads: reads.cast(),
                            ncubes,
                            rows: gr.rows,
                            nrows: gr.nrows,
                        },
                    );
                    MemoryContextSwitchTo(work_cx.cast());
                    MemoryContextReset(gran_cx.cast());
                    if !ok {
                        return false;
                    }
                }
            }
            for k in 0..ncu {
                let mut io = MergeIoCtx {
                    rel: index,
                    gran: grans.add(k),
                };
                let (mut nlive, mut ok) = (0u32, false);
                crate::pg_result(index, || {
                    sift_rs_preagg_pack_subtracted_cells(SiftRsPreaggPackSubtractedCellsArgs {
                        cd: cd.add(k),
                        cells_raw: (*grans.add(k)).cells.cast(),
                        ncells: (*grans.add(k)).ncells,
                        dist_read: sift_preagg_dist_read_try,
                        free_fn: sift_preagg_pfree_cb,
                        io_ctx: (&raw mut io).cast(),
                        cells_out: cells_buf.add(k),
                        dist_out: &mut dist_buf,
                        nlive_out: &mut nlive,
                        ok_out: &mut ok,
                    })
                });
                if !ok {
                    return false;
                }
                *first_data.add(k * 2 + 1) = nlive;
                if nlive > max_live {
                    max_live = nlive;
                }
            }
            if !sift_preagg_v2_cells_fit(ncubes, cd, 1, cells_buf, &dist_buf, u64::from(max_live)) {
                return false;
            }
            MemoryContextSwitchTo(outer.cast());
            *sec = CSecInput::default();
            (*sec).tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
            (*sec).data = sift_preagg_v2_assemble(
                ncubes,
                cd,
                ptr::null(),
                1,
                (*pp).hdr.flags,
                first_ptrs,
                cells_buf,
                &dist_buf,
                &raw mut (*sec).len,
            )
            .cast();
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
                    *sec.add(1) = CSecInput {
                        tag: sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                        data: ddata.cast(),
                        len: dlen,
                        ..CSecInput::default()
                    };
                    *nsections = 2;
                }
            }
            true
        })();
        MemoryContextSwitchTo(outer.cast());
        MemoryContextDelete(work_cx.cast());
        let _ = sift_part_read_granule_into;
        result
    }
}
mod patch;
pub(crate) use patch::*;
