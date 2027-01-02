use super::super::corr::{SiftContribPatchInputC, patched_contrib_section};
use super::super::delta::{SiftDeltaRowValsC, SiftPreaggReadsC, SiftStrCellC, repatch_cells, subtract_cells};
use super::super::merge::{SidecarReader, append_sections};
use super::super::payload::{Payload, PayloadSection};
use super::super::plan::SiftPreaggPlan;
use super::super::soa_pack::sift_preagg_v2_assemble;
use super::super::v2_join::sift_preagg_v2_cells_fit;
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::fold_changes::DeadPart;
pub use super::merge_parts::*;
use crate::c::sift_host_free;
pub(super) use crate::f2::consts::{SIFT_DICT_PART_MAX, SIFT_PAG_AGG_CAP};
pub(crate) use crate::f2::preagg::api::am::{sift_f2c_current_mem_ctx, sift_part_open_desc};
use crate::f2::preagg::common::host_alloc_array;
pub(super) use crate::f2::preagg::common::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_PART_ID, SIFT_DICT_KIND_STR, SIFT_PAG_HAS_PACKED_DIST, SIFT_PMEAS_F4,
    SIFT_PMEAS_INT64, SIFT_PREAGG_GRANULE,
};
pub(super) use crate::f2::preagg::part::{
    part_buf_append as sift_part_buf_append, preagg_patch_points as sift_preagg_patch_points,
    sift_host_stat_add as sift_stat_add,
};
pub(crate) use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
use crate::host::sift_granule_part_dict;
pub(crate) use crate::host::sift_part_read_section;
use crate::preagg::derived::abi::SiftDerivedRecord;
use crate::shared::{CPreaggGran, SiftPartBuf, SiftPreaggCubeDesc};
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_PER_FACT, SIFT_PDIM_DICT32,
    SIFT_PDIM_IMAGE32,
};
use sift_f2_preagg::delta_exec::{mark_subtract_cols, normalize_dim_values};
use sift_f2_preagg::merge_exec::pack_subtracted_cells;
use sift_f2_preagg::wire::DimKind;
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS};
use sift_f2_wire::tags::SiftSectionTag;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_f2_storage::host::SiftPartDictC;
pub(super) const SIFT_STAT_PREAGG_DICT_MERGE_VALUES: c_int = 33;
pub(super) use crate::host::{sift_granule_point_f8, sift_granule_point_ints};
#[inline]
pub(super) fn sift_granule_point_strs(
    v: &sift_pg_col::host::types::CGranuleView,
    col: c_int,
    rows: &[u16],
    out: &mut [SiftStrCellC],
) {
    let n = rows.len().min(out.len()) as u16;
    unsafe { crate::host::sift_granule_point_strs(v, col, rows.as_ptr(), n, out.as_mut_ptr().cast()) };
}
pub(super) use crate::f2::preagg::common::sift_part_granule_dir;
pub(super) use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
pub(super) use crate::f2::preagg::common::{sift_granule_chunk_len, sift_granule_f8, sift_granule_ints};
use crate::preagg::dict::load_part_dict;
#[inline]
pub(super) fn sift_granule_strs(v: &sift_pg_col::host::types::CGranuleView, col: c_int, out: &mut [SiftStrCellC]) {
    unsafe { crate::f2::preagg::common::sift_granule_strs(v, col, out.as_mut_ptr().cast()) }
}
pub(super) use crate::f2::preagg::common::MemoryContextMemAllocated;
pub(crate) use crate::host::sift_mem_allocset_create;
/* ---- 1. Delta subtraction & repatch replacing col/f2/preagg/delta.c ---- */
fn gather_rows<T: Copy>(rows: &[u32], values: &[MaybeUninit<T>], output: &mut [MaybeUninit<T>]) {
    for (slot, &row) in output.iter_mut().zip(rows) {
        *slot = values[row as usize];
    }
}
fn read_elem_col(
    v: &sift_pg_col::host::types::CGranuleView,
    col: c_int,
    rows: &[u32],
    kind: u32,
    iout: Option<&mut [i64]>,
    fout: Option<&mut [f64]>,
    isnull: Option<&mut [bool]>,
    sout: Option<&mut [SiftStrCellC]>,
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
            let r16 = host_alloc_array::<u16>(n, false);
            let out = sift_pg_base::guard::opt_slice_mut(r16.cast::<MaybeUninit<u16>>(), n);
            for (dst, &row) in out.iter_mut().zip(rows) {
                dst.write(row as u16);
            }
            if kind == SIFT_CELL_INT {
                let iout_p = iout.map_or(ptr::null_mut(), |s| s.as_mut_ptr());
                let isnull_p = isnull.map_or(ptr::null_mut(), |s| s.as_mut_ptr());
                sift_granule_point_ints(v, col, r16, n as u16, iout_p, isnull_p);
            } else if kind == SIFT_CELL_F8 {
                let fout_p = fout.map_or(ptr::null_mut(), |s| s.as_mut_ptr());
                let isnull_p = isnull.map_or(ptr::null_mut(), |s| s.as_mut_ptr());
                sift_granule_point_f8(v, col, r16, n as u16, fout_p, isnull_p);
            } else if let Some(sout) = sout {
                sift_granule_point_strs(v, col, opt_slice(r16, n), sout);
            }
            sift_host_free(r16);
            return true;
        }
        let cl = clen as usize;
        if kind == SIFT_CELL_STR {
            let all = host_alloc_array::<SiftStrCellC>(cl, false);
            sift_granule_strs(v, col, opt_slice_mut(all, cl));
            if let Some(sout) = sout {
                gather_rows::<SiftStrCellC>(
                    rows,
                    opt_slice(all.cast(), cl),
                    opt_slice_mut(sout.as_mut_ptr().cast(), n),
                );
            }
            sift_host_free(all);
        } else {
            let anull = host_alloc_array::<bool>(cl, false);
            if kind == SIFT_CELL_INT {
                let all = host_alloc_array::<i64>(cl, false);
                sift_granule_ints(v, col, all, anull);
                if let Some(iout) = iout {
                    gather_rows::<i64>(rows, opt_slice(all.cast(), cl), opt_slice_mut(iout.as_mut_ptr().cast(), n));
                }
                sift_host_free(all);
            } else {
                let all = host_alloc_array::<f64>(cl, false);
                sift_granule_f8(v, col, all, anull);
                if let Some(fout) = fout {
                    gather_rows::<f64>(rows, opt_slice(all.cast(), cl), opt_slice_mut(fout.as_mut_ptr().cast(), n));
                }
                sift_host_free(all);
            }
            if let Some(isnull) = isnull {
                gather_rows::<bool>(rows, opt_slice(anull.cast(), cl), opt_slice_mut(isnull.as_mut_ptr().cast(), n));
            }
            sift_host_free(anull);
        }
        true
    }
}
unsafe fn read_col_points(
    v: &sift_pg_col::host::types::CGranuleView,
    reads: &SiftPreaggReadsC,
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
    unsafe {
        let count = if is_elem { nerows } else { u32::from(nrows) };
        if count == 0 {
            return true;
        }
        let n = count as usize;
        if is_elem {
            return read_elem_col(
                v,
                leaf,
                sift_pg_base::guard::opt_slice(erows, nerows as usize),
                kind,
                (!iout.is_null()).then(|| opt_slice_mut(iout, n)),
                (!fout.is_null()).then(|| opt_slice_mut(fout, n)),
                (!isnull.is_null()).then(|| opt_slice_mut(isnull, n)),
                (!sout.is_null()).then(|| opt_slice_mut(sout, n)),
            );
        }
        if kind == SIFT_CELL_INT {
            sift_granule_point_ints(v, leaf, rows, nrows, iout, isnull);
        } else if kind == SIFT_CELL_F8 {
            sift_granule_point_f8(v, leaf, rows, nrows, fout, isnull);
        } else {
            sift_granule_point_strs(
                v,
                leaf,
                opt_slice(rows, usize::from(nrows)),
                opt_slice_mut(sout, usize::from(nrows)),
            );
        }
        let val_ptr = if kind == SIFT_CELL_INT { iout.cast() } else { fout.cast() };
        sift_preagg_patch_points((*reads).prior_patch, leaf, rows, nrows, kind as u8, val_ptr, isnull, sout)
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
pub(super) fn read_int_points(
    ctx: &PointReadCtx,
    leaf: c_int,
    is_elem: bool,
    cap: usize,
    iout: &mut *const i64,
    isnull: &mut *const bool,
) -> bool {
    unsafe {
        let ib = host_alloc_array::<i64>(cap, false);
        let nb = host_alloc_array::<bool>(cap, false);
        *iout = ib;
        *isnull = nb;
        read_col_points(
            &*ctx.v,
            &*ctx.reads,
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
pub(crate) fn sift_preagg_v2_subtract_cols(cd: &SiftPreaggCubeDesc, reads: &SiftPreaggReadsC, want: &mut [bool]) {
    mark_subtract_cols(cd, &reads.into(), want);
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
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
        let mut ok = false;
        'work: {
            let mut edim = [false; SIFT_PREAGG_MAX_DIMS];
            let mut emeas = [false; SIFT_PREAGG_MAX_MEAS];
            let mut edist = [false; SIFT_PREAGG_MAX_DIST];
            let (mut eenum, mut erows, mut nerows) = (false, ptr::null_mut(), 0u32);
            let (mut offsets, mut offsets_len) = (ptr::null(), 0u32);
            if elements && (cdr.ndims > 0 || cdr.nmeasures > 0) {
                if !super::exec_read::delta_elem_layout_exec(
                    &*cd,
                    &*v,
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
            let mut rv = <SiftDeltaRowValsC as sift_pg_base::zero::FromZeros>::new_zeroed();
            let ncells = (*gran).ncells;
            let work = callback_result(alloc_typed::<u8>((u64::from(ncells.max(1)) * size) as usize, false));
            let mut patch_dist = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
            if !read_rows(cd, v, rows, nrows, erows, nerows, &edim, &emeas, &edist, eenum, reads, &mut rv) {
                break 'work;
            }
            if ncells > 0 {
                sift_pg_base::guard::copy_opt((*gran).cells.cast::<u8>(), work, (u64::from(ncells) * size) as usize);
            }
            let sidecars = SidecarReader::new((*gran).rel, gran);
            let gran_ref = &mut *gran;
            let elem_offsets =
                (!offsets.is_null() && offsets_len > 0).then(|| opt_slice(offsets, offsets_len as usize));
            ok = crate::pg_result_val(gran_ref.rel.cast::<sift_abi::HostRel>().as_ref(), || {
                subtract_cells(
                    cdr,
                    opt_slice_mut(work, ncells as usize * cdr.cell_size()),
                    gran_ref.dist.len as u32,
                    &mut patch_dist,
                    &rv,
                    opt_slice(rows, usize::from(nrows)),
                    nerows,
                    elem_offsets,
                    &edim,
                    &emeas,
                    edist,
                    eenum,
                    &*reads,
                    &sidecars,
                )
            });
            if ok {
                if patch_dist.len > 0 {
                    let _prev = sift_pg_base::pg::PgMcxtGuard::switch(gran_ref.cx.cast());
                    sift_part_buf_append(&mut gran_ref.dist, opt_slice(patch_dist.data, patch_dist.len as usize));
                    drop(_prev);
                }
                if ncells > 0 {
                    sift_pg_base::guard::copy_opt(
                        work,
                        gran_ref.cells.cast::<u8>(),
                        (u64::from(ncells) * size) as usize,
                    );
                }
            }
        }
        if !(*reads).peak_bytes.is_null() {
            *(*reads).peak_bytes = MemoryContextMemAllocated(old.cast(), true);
        }
        drop(_mcxt);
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
        let gran = &*gran;
        let cdr = &*cd;
        if cdr.nsketches != 0 || cdr.meas_kind[m as usize] != SIFT_PMEAS_INT64 || (cdr.flags & SIFT_PCUBE_PER_FACT) != 0
        {
            return false;
        }
        let size = cdr.cell_size() as u64;
        let mut rv = <SiftDeltaRowValsC as sift_pg_base::zero::FromZeros>::new_zeroed();
        let ncells = gran.ncells;
        let work = callback_result(alloc_typed::<u8>((u64::from(ncells.max(1)) * size) as usize, false));
        let edim = [false; SIFT_PREAGG_MAX_DIMS];
        let emeas = [false; SIFT_PREAGG_MAX_MEAS];
        let edist = [false; SIFT_PREAGG_MAX_DIST];
        let mut reads = SiftPreaggReadsC::default();
        reads.meas = 1u32 << (m as u32);
        if !read_rows(cd, v, rows, nrows, ptr::null(), 0, &edim, &emeas, &edist, false, &reads, &mut rv) {
            return false;
        }
        if ncells > 0 {
            sift_pg_base::guard::copy_opt(gran.cells.cast::<u8>(), work, (u64::from(ncells) * size) as usize);
        }
        let ok = crate::pg_result_val(None, || {
            let cells = opt_slice_mut(work, ncells as usize * cdr.cell_size());
            let (values, isnull) = (opt_slice(values, usize::from(nrows)), opt_slice(isnull, usize::from(nrows)));
            repatch_cells(cdr, cells, &rv, m.max(0) as usize, values, isnull)
        });
        if ok && ncells > 0 {
            sift_pg_base::guard::copy_opt(work, gran.cells.cast::<u8>(), (u64::from(ncells) * size) as usize);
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
    plan.cube[..plan.ncubes.max(0) as usize].iter().any(cube_keeps_fact_lists)
}
/// The payload of `target` without the rows that `deltas` say are deleted.
/// Returns `None` if they cannot be taken out of it.
///
/// # Safety
/// `target` is a record of `index`, the rows are in parts of `base_rel`, and the current context outlives `'a`.
pub(crate) fn sift_preagg_dv_subtract_section<'a>(
    index: &sift_abi::HostRel,
    base_rel: &sift_abi::HostRel,
    group_leaf: c_int,
    target: &SiftDerivedRecord,
    deltas: &[DeadPart],
) -> Option<Payload<'a>> {
    let (index, base_rel) = (index.as_ptr(), base_rel.as_ptr());
    unsafe {
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let work_cx = sift_mem_allocset_create(outer.cast(), c"sift preagg dv subtract".as_ptr());
        let gran_cx = sift_mem_allocset_create(work_cx.cast(), c"sift preagg dv granule".as_ptr());
        let mut work_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(work_cx.cast()));
        let result = (|| {
            let target_part = sift_part_open_desc(index, &target.part, SIFT_DERIVED_PART_ID);
            let pp = sift_preagg_part_open(index, target_part);
            let Some(header) = pp.as_ref().map(|part| &part.hdr) else {
                return None;
            };
            if header.ncubes < 1 || header.ncubes as usize > SIFT_PREAGG_MAX_CUBES || header.ngranules != 1 {
                return None;
            }
            let flags = header.flags;
            let ncubes = i32::from(header.ncubes);
            let ncu = ncubes as usize;
            let cd = host_alloc_array::<SiftPreaggCubeDesc>(ncu, false);
            sift_pg_base::guard::copy_opt((*pp).cube.as_ptr(), cd, ncu);
            let cell_dicts = host_alloc_array::<*const SiftPartDictC>(ncu * SIFT_PREAGG_MAX_DIMS, true);
            let grans = host_alloc_array::<CPreaggGran>(ncu, true);
            let reads = host_alloc_array::<SiftPreaggReadsC>(ncu, true);
            let cells_buf = host_alloc_array::<SiftPartBuf>(ncu, true);
            let mut dist_buf = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
            let first_data = host_alloc_array::<u32>(ncu * 2, true);
            let first_ptrs = host_alloc_array::<*mut u32>(ncu, true);
            let offsets = sift_pg_base::guard::opt_slice_mut(first_data, ncu * 2);
            let mut max_live = 0u32;
            for k in 0..ncu {
                let dicts = opt_slice_mut(cell_dicts.add(k * SIFT_PREAGG_MAX_DIMS), SIFT_PREAGG_MAX_DIMS);
                let ck = &sift_pg_base::guard::opt_slice(cd, ncu)[k];
                if ck.nsketches != 0 || cube_keeps_fact_lists(ck) {
                    return None;
                }
                for d in 0..(ck.ndims as usize) {
                    if ck.dim_kind[d] == SIFT_PDIM_IMAGE32 {
                        return None;
                    }
                    if ck.dim_kind[d] == SIFT_PDIM_DICT32 {
                        let pd = load_part_dict(
                            index.cast::<sift_abi::HostRel>().as_ref(),
                            &*target_part,
                            c_int::from(ck.dim_leaf[d]),
                        );
                        dicts[d] = pd;
                        if pd.is_null() {
                            return None;
                        }
                    }
                }
                sift_preagg_gran_read(index, pp, k as c_int, 0, grans.add(k));
                if (*grans.add(k)).ncells == 0 {
                    return None;
                }
                let m_mask = if ck.nmeasures >= 32 { u32::MAX } else { (1u32 << ck.nmeasures) - 1 };
                let d_mask = if ck.ndistinct >= 32 { u32::MAX } else { (1u32 << ck.ndistinct) - 1 };
                let mut fsum = 0u32;
                for m in 0..(ck.nmeasures as usize).min(32) {
                    if ck.meas_kind[m] >= SIFT_PMEAS_F4 {
                        fsum |= 1u32 << (m as u32);
                    }
                }
                let r = &mut opt_slice_mut(reads, ncu)[k];
                r.meas = m_mask;
                r.minmax = m_mask;
                r.dist = d_mask;
                r.float_sum = fsum;
                r.cell_dict = dicts.as_ptr();
            }
            for dp in deltas {
                let bpart = sift_part_open_desc(base_rel, &dp.desc, dp.part_id);
                let bdir = sift_part_granule_dir(&*base_rel, &*bpart);
                let bcols =
                    if !bpart.is_null() { c_int::from((*bpart.cast::<super::abi::CPart>()).hdr().ncols) } else { 0 };
                let want = sift_pg_base::pg::error::callback_result(alloc_typed::<bool>(bcols.max(1) as usize, true));
                for k in 0..ncu {
                    sift_preagg_v2_subtract_cols(
                        &*cd.add(k),
                        &*reads.add(k),
                        opt_slice_mut(want, bcols.max(0) as usize),
                    );
                    if ((*cd.add(k)).flags & SIFT_PCUBE_ELEMENTS) != 0 && group_leaf >= 0 && group_leaf < bcols {
                        opt_slice_mut(want, bcols as usize)[group_leaf as usize] = true;
                    }
                }
                for gr in dp.granules.iter() {
                    let _gran_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gran_cx.cast());
                    let ok = super::exec_read::gran_open_and_subtract_exec(
                        &*base_rel,
                        &*bpart.cast(),
                        &*bdir.add(gr.granule as usize),
                        gr.granule,
                        want,
                        cd,
                        grans,
                        reads.cast(),
                        ncubes,
                        gr.rows.as_ptr(),
                        gr.rows.len() as u16,
                    );
                    drop(_gran_mcxt);
                    MemoryContextReset(gran_cx.cast());
                    if !ok {
                        return None;
                    }
                }
            }
            for k in 0..ncu {
                let gran = &*grans.add(k);
                let mut packed = None;
                crate::pg_result(index, || {
                    let (cube, sidecars) = (&mut *cd.add(k), SidecarReader::new(index, gran));
                    let (mut cells, mut dist) = (Vec::new(), Vec::new());
                    let live = pack_subtracted_cells(
                        cube,
                        opt_slice(gran.cells.cast::<u8>(), gran.ncells as usize * cube.cell_size()),
                        gran.ncells as usize,
                        dist_buf.len as u32,
                        &mut |dref| sidecars.distinct(dref),
                        &mut cells,
                        &mut dist,
                    )?;
                    if let Some((nlive, flags)) = live
                        && append_sections(&mut *cells_buf.add(k), &cells, &mut dist_buf, &dist)?
                    {
                        cube.flags = flags;
                        cube.max_groups_per_gran = nlive;
                        packed = Some(nlive);
                    }
                    Ok(())
                });
                let Some(nlive) = packed else {
                    return None;
                };
                offsets[k * 2 + 1] = nlive;
                if nlive > max_live {
                    max_live = nlive;
                }
            }
            if !sift_preagg_v2_cells_fit(ncubes, cd, 1, cells_buf, &dist_buf, u64::from(max_live)) {
                return None;
            }
            let first = opt_slice_mut(first_ptrs, ncu);
            for (slot, pair) in first.iter_mut().zip(offsets.chunks_exact_mut(2)) {
                *slot = pair.as_mut_ptr();
            }
            work_mcxt.take();
            let mut len = 0u64;
            let left =
                sift_preagg_v2_assemble(ncubes, cd, ptr::null(), 1, flags, first_ptrs, cells_buf, &dist_buf, &mut len);
            let mut payload = Payload::new(PayloadSection::new(
                SiftSectionTag::SecPreagg,
                opt_slice(left.cast::<u8>(), len as usize),
            ));
            crate::pg_result(index, || payload.push_copy(&*index, &*target_part, SiftSectionTag::SecDicts));
            Some(payload)
        })();
        work_mcxt.take();
        MemoryContextDelete(work_cx.cast());
        result
    }
}
mod patch;
pub(crate) use patch::*;
