use super::{PREAGG_SPAN_BYTES, SIZEOF_SOA_GRAN, sift_r3_chunk_ctx};
use crate::c::sift_host_free;
use crate::f2::storage::common::{pg_alloc_cur, pg_alloc_in};
use crate::f2::storage::preagg::types::{
    SiftPreaggCubeDesc, SiftPreaggMeasure, SiftPreaggReadSpec, read_spec_to_rust,
};
use crate::f2::storage::preagg::v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, CPreaggSpan, SIFT_PAG_WIRE_LEGACY_V2, SIFT_PAG_WIRE_SOA,
    align8, layout_wire_cell_size,
};
use crate::host::{SiftPreaggSoaGran, sift_preagg_soa_gran_unpack_projected};
#[cfg(feature = "testing")]
use crate::host::{record_decode_blocks, record_soa_decode_phase, sift_preagg_read_stats};
use core::cell::RefCell;
use core::mem::size_of;
use core::{ptr, slice};
use sift_f2_preagg::soa::pack::SIFT_SOA_SLICE_ROW;
use sift_f2_preagg::soa::prune::{PreaggReadSpec, SoaDecodeStats, SoaSkipPlan};
use sift_f2_preagg::soa_read::{
    PreaggSoaGran, soa_decode_planned_blocks_into, soa_decode_planned_blocks_into_soa,
    soa_gran_unpack_projected_into,
};
use sift_pg_base::backend_cell::PgBackendCell;
use sift_f2_preagg::wire::cube::compact_gran_unpack_into;
use sift_host::SiftError;
pub(super) fn span_unref(span: *mut CPreaggSpan) {
    if span.is_null() {
        return;
    }
    unsafe {
        (*span).refs -= 1;
        if (*span).refs == 0 {
            if !(*span).owned.is_null() {
                sift_host_free((*span).owned);
            }
            sift_host_free(span);
        }
    }
}
pub(super) fn borrow_cell_span(
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    mlen: usize,
    span_out: &mut *mut CPreaggSpan,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let aligned = align8(mlen as u64) as usize;
        if !r.cell_span.is_null() && (*r.cell_span).refs == 1 {
            r.cell_used = 0;
        }
        let need_new = r.cell_span.is_null() || r.cell_used + (aligned as u64) > (*r.cell_span).cap;
        if need_new {
            let cap = (PREAGG_SPAN_BYTES as usize).max(aligned);
            span_unref(r.cell_span);
            let raw =
                pg_alloc_in(read_cx, size_of::<CPreaggSpan>() + cap, false)?.cast::<CPreaggSpan>();
            raw.write(CPreaggSpan {
                refs: 1,
                _pad: 0,
                cap: cap as u64,
                owned: ptr::null_mut(),
            });
            r.cell_span = raw;
            r.cell_used = 0;
        }
        let dst = r
            .cell_span
            .cast::<u8>()
            .add(size_of::<CPreaggSpan>() + r.cell_used as usize);
        r.cell_used += aligned as u64;
        *span_out = r.cell_span;
        Ok(dst)
    }
}
fn unpack_v2_cells(cd: &SiftPreaggCubeDesc, src: &[u8], dst: &mut [u8], ncells: u32) {
    let csize = cd.cell_size();
    let wsize = layout_wire_cell_size(cd, SIFT_PAG_WIRE_LEGACY_V2) as usize;
    for i in 0..(ncells as usize) {
        let s = &src[i * wsize..(i + 1) * wsize];
        let d = &mut dst[i * csize..(i + 1) * csize];
        d[..144].fill(0);
        d[..48].copy_from_slice(&s[..48]);
        if csize > 144 {
            d[144..csize].copy_from_slice(&s[48..wsize]);
        }
    }
}
fn cell_dest<'a>(
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    bytes: usize,
    span_out: &mut *mut CPreaggSpan,
) -> Result<&'a mut [u8], SiftError> {
    let dst = if borrow {
        borrow_cell_span(r, read_cx, bytes, span_out)?
    } else {
        pg_alloc_cur(bytes, false)?
    };
    Ok(unsafe { slice::from_raw_parts_mut(dst, bytes) })
}
fn unpack_soa_only(
    cd: &SiftPreaggCubeDesc,
    raw: &[u8],
    spec: *const sift_abi::handles::SiftAggSpec,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    unsafe {
        let soa = pg_alloc_cur(SIZEOF_SOA_GRAN, true)?.cast::<u8>();
        let ok = sift_preagg_soa_gran_unpack_projected(
            cd,
            raw.as_ptr().cast(),
            raw.len() as u64,
            spec.cast(),
            &mut out.cells,
            soa.cast(),
            &mut out.ncells,
            &mut out.pruned_all,
        );
        if ok && out.ncells > 0 && out.cells.is_null() {
            out.soa = soa.cast();
        } else {
            sift_host_free(soa);
        }
        Ok(ok)
    }
}

fn unpack_byte_cells(
    cd: &SiftPreaggCubeDesc,
    layout: u32,
    raw: &[u8],
    spec: Option<&SiftPreaggReadSpec>,
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    let mut dst: Result<*mut u8, SiftError> = Ok(ptr::null_mut());
    let span = &mut out.span;
    let alloc = |bytes| match cell_dest(r, read_cx, borrow, bytes, span) {
        Ok(buf) => {
            dst = Ok(buf.as_mut_ptr());
            Some(buf)
        }
        Err(e) => {
            dst = Err(e);
            None
        }
    };
    let ncells = if layout == SIFT_PAG_WIRE_SOA {
        unpack_soa_slice(cd, raw, spec, &mut out.pruned_all, alloc)
    } else {
        compact_gran_unpack_into(cd, raw, alloc).ok()
    };
    let dst = dst?;
    let Some(ncells) = ncells else {
        if !borrow && !dst.is_null() {
            unsafe { sift_host_free(dst) };
        }
        return Ok(false);
    };
    out.ncells = ncells as u32;
    out.cells = if ncells > 0 {
        dst.cast()
    } else {
        if !borrow && !dst.is_null() {
            unsafe { sift_host_free(dst) };
        }
        ptr::null_mut()
    };
    Ok(true)
}
fn unpack_soa_slice<'a>(
    c_cd: &SiftPreaggCubeDesc,
    raw: &[u8],
    spec: Option<&SiftPreaggReadSpec>,
    pruned_all: &mut bool,
    alloc: impl FnOnce(usize) -> Option<&'a mut [u8]>,
) -> Option<usize> {
    unsafe {
        let budget = spec.map_or(ptr::null_mut(), |s| s.budget_exceeded);
        let rs = spec.map(|s| read_spec_to_rust(s));
        let res = soa_gran_unpack_projected_into(c_cd, raw, rs.as_ref(), alloc).ok()?;
        if !budget.is_null() {
            budget.write(res.budget_exceeded);
        }
        *pruned_all = res.pruned_all;
        #[cfg(feature = "testing")]
        if !res.budget_exceeded {
            record_decode_blocks(
                res.stats.blocks_decoded,
                res.stats.blocks_pruned,
                res.stats.stream_bytes_decoded,
            );
            if let Some(&kind) = raw.first().filter(|_| res.ncells > 0) {
                record_soa_decode_phase(c_cd, kind, res.ncells);
            }
        }
        Some(res.ncells)
    }
}

pub(super) fn unpack_cells_into(
    pp: &CPreaggPart,
    cd: &SiftPreaggCubeDesc,
    r: &mut CPreaggRead,
    layout: u32,
    byte_dir: bool,
    borrow: bool,
    raw: &[u8],
    mlen: usize,
    spec: *const SiftPreaggReadSpec,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    let read_cx = unsafe { sift_r3_chunk_ctx(pp.read.cast()) };
    if !byte_dir {
        let dst = cell_dest(r, read_cx.cast(), borrow, mlen, &mut out.span)?;
        out.cells = dst.as_mut_ptr().cast();
        out.borrowed = borrow;
        #[cfg(feature = "testing")]
        count_cell_dest(borrow);
        if layout == SIFT_PAG_WIRE_LEGACY_V2 {
            unpack_v2_cells(cd, raw, dst, out.ncells);
        } else {
            dst.copy_from_slice(&raw[..mlen]);
        }
        return Ok(true);
    }
    let rspec = unsafe { spec.as_ref() };
    let soa_only = layout == SIFT_PAG_WIRE_SOA
        && rspec.is_some_and(|s| s.soa_only)
        && raw.first() != Some(&SIFT_SOA_SLICE_ROW);
    let ok = if soa_only {
        unpack_soa_only(cd, raw, spec.cast(), out)?
    } else {
        unpack_byte_cells(cd, layout, raw, rspec, r, read_cx.cast(), borrow, out)?
    };
    if !ok {
        return Ok(false);
    }
    out.borrowed = borrow && out.soa.is_null();
    #[cfg(feature = "testing")]
    if !borrow || !out.cells.is_null() {
        count_cell_dest(borrow);
    }
    Ok(true)
}
pub(super) struct UnpackPlannedSoaArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(super) pp: &'a0 CPreaggPart,
    pub(super) cd: &'a1 SiftPreaggCubeDesc,
    pub(super) r: &'a2 mut CPreaggRead,
    pub(super) borrow: bool,
    pub(super) plan: &'a3 SoaSkipPlan,
    pub(super) blocks: &'a4 [&'a4 [u8]],
    pub(super) r_spec: &'a5 PreaggReadSpec,
    pub(super) c_spec: &'a5 SiftPreaggReadSpec,
    pub(super) out: &'a6 mut CPreaggGran,
}

fn alloc_copy_cur<T: Copy>(src: &[T]) -> Result<*mut T, SiftError> {
    if src.is_empty() {
        return Ok(ptr::null_mut());
    }
    let bytes = src.len().saturating_mul(size_of::<T>());
    let dst = pg_alloc_cur(bytes, false)?.cast::<T>();
    unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
    Ok(dst)
}

static PLANNED_SOA_SCRATCH: PgBackendCell<RefCell<Option<PreaggSoaGran>>> =
    PgBackendCell::new(RefCell::new(None));

fn finish_planned_decode(
    cd: &SiftPreaggCubeDesc,
    slice_kind: u8,
    c_spec: &SiftPreaggReadSpec,
    budget_exceeded: bool,
    pruned_all: bool,
    ncells: usize,
    #[cfg_attr(not(feature = "testing"), allow(unused_variables))] stats: &SoaDecodeStats,
    out: &mut CPreaggGran,
) {
    if !c_spec.budget_exceeded.is_null() {
        unsafe { c_spec.budget_exceeded.write(budget_exceeded) };
    }
    out.pruned_all = pruned_all;
    #[cfg(feature = "testing")]
    if !budget_exceeded {
        record_decode_blocks(
            stats.blocks_decoded,
            stats.blocks_pruned,
            stats.stream_bytes_decoded,
        );
        if ncells > 0 {
            record_soa_decode_phase(cd, slice_kind, ncells);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (cd, slice_kind, ncells);
}

fn unpack_planned_soa_only(
    cd: &SiftPreaggCubeDesc,
    plan: &SoaSkipPlan,
    blocks: &[&[u8]],
    r_spec: &PreaggReadSpec,
    c_spec: &SiftPreaggReadSpec,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    PLANNED_SOA_SCRATCH.with(|cell| {
        let mut slot = cell.borrow_mut();
        let soa = slot.get_or_insert_with(PreaggSoaGran::default);
        let Ok(res) =
            soa_decode_planned_blocks_into_soa(cd, plan, blocks, Some(r_spec), soa)
        else {
            return Ok(false);
        };
        finish_planned_decode(
            cd,
            plan.slice_kind,
            c_spec,
            res.budget_exceeded,
            res.pruned_all,
            res.ncells,
            &res.stats,
            out,
        );
        if res.budget_exceeded || res.ncells == 0 {
            out.ncells = 0;
            out.cells = ptr::null_mut();
            return Ok(true);
        }
        let soa_ptr = pg_alloc_cur(SIZEOF_SOA_GRAN, true)?.cast::<SiftPreaggSoaGran>();
        let out_g = unsafe { &mut *soa_ptr };
        out_g.ncells = soa.ncells as u32;
        out_g.dim_mask = soa.dim_mask;
        out_g.meas_mask = soa.meas_mask;
        out_g.row_count = alloc_copy_cur(&soa.row_count)?;
        if let Some(ref nm) = soa.dim_null_mask {
            out_g.dim_null_mask = alloc_copy_cur(nm)?;
        }
        if let Some(ref gf) = soa.grp_flags {
            out_g.grp_flags = alloc_copy_cur(gf)?;
        }
        for d in 0..usize::from(cd.ndims) {
            if !soa.dim_u32[d].is_empty() {
                out_g.dim_u32[d] = alloc_copy_cur(&soa.dim_u32[d])?;
            }
            if !soa.dim_i64[d].is_empty() {
                out_g.dim_i64[d] = alloc_copy_cur(&soa.dim_i64[d])?;
            }
        }
        for m in 0..usize::from(cd.nmeasures) {
            if !soa.meas[m].is_empty() {
                let n = soa.meas[m].len();
                let dst = pg_alloc_cur(n.saturating_mul(size_of::<SiftPreaggMeasure>()), false)?
                    .cast::<SiftPreaggMeasure>();
                let out_slice = unsafe { slice::from_raw_parts_mut(dst, n) };
                for (slot, &pm) in out_slice.iter_mut().zip(&soa.meas[m]) {
                    *slot = SiftPreaggMeasure::from(pm);
                }
                out_g.meas[m] = dst;
            }
        }
        out.soa = soa_ptr.cast();
        out.cells = ptr::null_mut();
        out.ncells = res.ncells as u32;
        Ok(true)
    })
}

pub(super) fn unpack_planned_soa_into(
    UnpackPlannedSoaArgs {
        pp,
        cd,
        r,
        borrow,
        plan,
        blocks,
        r_spec,
        c_spec,
        out,
    }: UnpackPlannedSoaArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    if c_spec.soa_only && plan.slice_kind != SIFT_SOA_SLICE_ROW {
        let ok = unpack_planned_soa_only(cd, plan, blocks, r_spec, c_spec, out)?;
        if ok {
            out.borrowed = false;
            #[cfg(feature = "testing")]
            if !borrow || !out.cells.is_null() {
                count_cell_dest(borrow);
            }
        }
        return Ok(ok);
    }
    let read_cx = unsafe { sift_r3_chunk_ctx(pp.read.cast()) };
    let mut dst: Result<*mut u8, SiftError> = Ok(ptr::null_mut());
    let span = &mut out.span;
    let alloc = |bytes| match cell_dest(r, read_cx.cast(), borrow, bytes, span) {
        Ok(buf) => {
            dst = Ok(buf.as_mut_ptr());
            Some(buf)
        }
        Err(e) => {
            dst = Err(e);
            None
        }
    };
    let res = soa_decode_planned_blocks_into(cd, plan, blocks, Some(r_spec), alloc).ok();
    let dst = dst?;
    let Some(res) = res else {
        if !borrow && !dst.is_null() {
            unsafe { sift_host_free(dst) };
        }
        return Ok(false);
    };
    finish_planned_decode(
        cd,
        plan.slice_kind,
        c_spec,
        res.budget_exceeded,
        res.pruned_all,
        res.ncells,
        &res.stats,
        out,
    );
    out.ncells = res.ncells as u32;
    out.cells = if res.ncells > 0 {
        dst.cast()
    } else {
        if !borrow && !dst.is_null() {
            unsafe { sift_host_free(dst) };
        }
        ptr::null_mut()
    };
    out.borrowed = borrow;
    #[cfg(feature = "testing")]
    if !borrow || !out.cells.is_null() {
        count_cell_dest(borrow);
    }
    Ok(true)
}

#[cfg(feature = "testing")]
fn count_cell_dest(borrow: bool) {
    unsafe {
        if borrow {
            sift_preagg_read_stats.cell_borrows += 1;
        } else {
            sift_preagg_read_stats.cell_allocs += 1;
        }
    }
}
