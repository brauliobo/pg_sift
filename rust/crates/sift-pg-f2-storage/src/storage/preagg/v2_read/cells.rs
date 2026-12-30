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
use crate::host::SiftPreaggSoaGran;
#[cfg(feature = "testing")]
use crate::host::{record_decode_blocks, record_soa_decode_phase, sift_preagg_read_stats};
use core::cell::RefCell;
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::soa::pack::SIFT_SOA_SLICE_ROW;
use sift_f2_preagg::soa::prune::{PreaggReadSpec, SoaDecodeStats, SoaSkipPlan};
use sift_f2_preagg::soa_read::{
    PreaggSoaGran, soa_decode_planned_blocks_into, soa_decode_planned_blocks_into_soa,
    soa_gran_unpack_projected_into, soa_gran_unpack_projected_into_soa,
};
use sift_f2_preagg::wire::cube::compact_gran_unpack_into;
use sift_host::SiftError;
use sift_pg_base::backend_cell::PgBackendCell;

const _: () = assert!(core::mem::align_of::<SiftPreaggMeasure>() <= 8);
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
            let old = r.cell_span;
            r.cell_span = ptr::null_mut();
            r.cell_used = 0;
            span_unref(old);
            let raw =
                pg_alloc_in(read_cx, size_of::<CPreaggSpan>() + cap, false)?.cast::<CPreaggSpan>();
            raw.write(CPreaggSpan {
                refs: 1,
                _pad: 0,
                cap: cap as u64,
                owned: ptr::null_mut(),
            });
            r.cell_span = raw;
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
    Ok(unsafe { sift_pg_base::guard::opt_slice_mut(dst, bytes) })
}
fn unpack_soa_only(
    cd: &SiftPreaggCubeDesc,
    raw: &[u8],
    c_spec: &SiftPreaggReadSpec,
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    let r_spec = unsafe { read_spec_to_rust(c_spec) };
    let slice_kind = raw.first().copied().unwrap_or(0);
    decode_and_materialize_soa(cd, slice_kind, c_spec, r, read_cx, borrow, out, |soa| {
        soa_gran_unpack_projected_into_soa(cd, raw, Some(&r_spec), soa).ok()
    })
}

fn finish_byte_cells_out(
    out: &mut CPreaggGran,
    dst: *mut u8,
    ncells: Option<usize>,
    borrow: bool,
) -> bool {
    let Some(ncells) = ncells else {
        if !borrow && !dst.is_null() {
            unsafe { sift_host_free(dst) };
        }
        out.span = ptr::null_mut();
        out.cells = ptr::null_mut();
        out.ncells = 0;
        return false;
    };
    out.ncells = ncells as u32;
    out.cells = if ncells > 0 {
        dst.cast()
    } else {
        if !borrow && !dst.is_null() {
            unsafe { sift_host_free(dst) };
        }
        out.span = ptr::null_mut();
        ptr::null_mut()
    };
    true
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
    Ok(finish_byte_cells_out(out, dst, ncells, borrow))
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
    let ok = if let Some(c_spec) = rspec.filter(|_| soa_only) {
        unpack_soa_only(cd, raw, c_spec, r, read_cx.cast(), borrow, out)?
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

#[inline]
fn slab_reserve<T>(off: &mut usize, count: usize) -> usize {
    let at = *off;
    let bytes = count.saturating_mul(size_of::<T>());
    *off = at.saturating_add(align8(bytes as u64) as usize);
    at
}

#[inline]
unsafe fn slab_write_copy<T: Copy>(base: *mut u8, off: &mut usize, src: &[T]) -> *mut T {
    if src.is_empty() {
        return ptr::null_mut();
    }
    let at = slab_reserve::<T>(off, src.len());
    unsafe {
        let dst = base.add(at).cast::<T>();
        sift_pg_base::guard::copy_opt(src.as_ptr(), dst, src.len());
        dst
    }
}

/// Packs `SiftPreaggSoaGran` and all its projected column arrays into one
/// 8-byte-aligned contiguous slab: reused from `r.cell_span` when `borrow` is
/// true (0 `AllocSetAlloc` after the first granule), or a single `pg_alloc_cur`
/// when `borrow` is false.
fn materialize_soa_gran(
    cd: &SiftPreaggCubeDesc,
    soa: &PreaggSoaGran,
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    out: &mut CPreaggGran,
) -> Result<(), SiftError> {
    let nd = usize::from(cd.ndims);
    let nm = usize::from(cd.nmeasures);
    let mut total = align8(SIZEOF_SOA_GRAN as u64) as usize;
    if !soa.row_count.is_empty() {
        let _ = slab_reserve::<u64>(&mut total, soa.row_count.len());
    }
    if let Some(ref mask) = soa.dim_null_mask
        && !mask.is_empty()
    {
        let _ = slab_reserve::<u16>(&mut total, mask.len());
    }
    if let Some(ref gf) = soa.grp_flags
        && !gf.is_empty()
    {
        let _ = slab_reserve::<u8>(&mut total, gf.len());
    }
    for d in 0..nd {
        if !soa.dim_u32[d].is_empty() {
            let _ = slab_reserve::<u32>(&mut total, soa.dim_u32[d].len());
        }
        if !soa.dim_i64[d].is_empty() {
            let _ = slab_reserve::<i64>(&mut total, soa.dim_i64[d].len());
        }
    }
    for m in 0..nm {
        if !soa.meas[m].is_empty() {
            let _ = slab_reserve::<SiftPreaggMeasure>(&mut total, soa.meas[m].len());
        }
    }
    let base = if borrow {
        borrow_cell_span(r, read_cx, total, &mut out.span)?
    } else {
        pg_alloc_cur(total, false)?
    };
    unsafe {
        sift_pg_base::guard::opt_slice_mut(base, SIZEOF_SOA_GRAN)
            .fill(sift_pg_base::zero::FromZeros::new_zeroed());
        let soa_ptr = base.cast::<SiftPreaggSoaGran>();
        let out_g = &mut *soa_ptr;
        let mut off = align8(SIZEOF_SOA_GRAN as u64) as usize;
        out_g.ncells = soa.ncells as u32;
        out_g.dim_mask = soa.dim_mask;
        out_g.meas_mask = soa.meas_mask;
        out_g.row_count = slab_write_copy(base, &mut off, &soa.row_count);
        if let Some(ref mask) = soa.dim_null_mask {
            out_g.dim_null_mask = slab_write_copy(base, &mut off, mask);
        }
        if let Some(ref gf) = soa.grp_flags {
            out_g.grp_flags = slab_write_copy(base, &mut off, gf);
        }
        for d in 0..nd {
            if !soa.dim_u32[d].is_empty() {
                out_g.dim_u32[d] = slab_write_copy(base, &mut off, &soa.dim_u32[d]);
            }
            if !soa.dim_i64[d].is_empty() {
                out_g.dim_i64[d] = slab_write_copy(base, &mut off, &soa.dim_i64[d]);
            }
        }
        for m in 0..nm {
            if !soa.meas[m].is_empty() {
                let n = soa.meas[m].len();
                let at = slab_reserve::<SiftPreaggMeasure>(&mut off, n);
                let dst = base.add(at).cast::<SiftPreaggMeasure>();
                let out_slice = sift_pg_base::guard::opt_slice_mut(dst, n);
                for (slot, &pm) in out_slice.iter_mut().zip(&soa.meas[m]) {
                    *slot = SiftPreaggMeasure::from(pm);
                }
                out_g.meas[m] = dst;
            }
        }
        out.soa = soa_ptr.cast();
        out.cells = ptr::null_mut();
        out.ncells = soa.ncells as u32;
    }
    Ok(())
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

fn decode_and_materialize_soa(
    cd: &SiftPreaggCubeDesc,
    slice_kind: u8,
    c_spec: &SiftPreaggReadSpec,
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    out: &mut CPreaggGran,
    decode: impl FnOnce(&mut PreaggSoaGran) -> Option<sift_f2_preagg::soa_read::SoaReuseResult>,
) -> Result<bool, SiftError> {
    PLANNED_SOA_SCRATCH.with(|cell| {
        let mut slot = cell.borrow_mut();
        let soa = slot.get_or_insert_with(PreaggSoaGran::default);
        let Some(res) = decode(soa) else {
            return Ok(false);
        };
        finish_planned_decode(
            cd,
            slice_kind,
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
            out.soa = ptr::null_mut();
            out.span = ptr::null_mut();
            return Ok(true);
        }
        materialize_soa_gran(cd, soa, r, read_cx, borrow, out)?;
        Ok(true)
    })
}

fn unpack_planned_soa_only(
    cd: &SiftPreaggCubeDesc,
    plan: &SoaSkipPlan,
    blocks: &[&[u8]],
    r_spec: &PreaggReadSpec,
    c_spec: &SiftPreaggReadSpec,
    r: &mut CPreaggRead,
    read_cx: *mut sift_abi::HostMemCtx,
    borrow: bool,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    decode_and_materialize_soa(
        cd,
        plan.slice_kind,
        c_spec,
        r,
        read_cx,
        borrow,
        out,
        |soa| soa_decode_planned_blocks_into_soa(cd, plan, blocks, Some(r_spec), soa).ok(),
    )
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
    let read_cx = unsafe { sift_r3_chunk_ctx(pp.read.cast()) };
    if c_spec.soa_only && plan.slice_kind != SIFT_SOA_SLICE_ROW {
        let ok = unpack_planned_soa_only(
            cd,
            plan,
            blocks,
            r_spec,
            c_spec,
            r,
            read_cx.cast(),
            borrow,
            out,
        )?;
        if ok {
            out.borrowed = false;
            #[cfg(feature = "testing")]
            if !borrow || !out.cells.is_null() {
                count_cell_dest(borrow);
            }
        }
        return Ok(ok);
    }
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
        finish_byte_cells_out(out, dst, None, borrow);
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
    finish_byte_cells_out(out, dst, Some(res.ncells), borrow);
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
