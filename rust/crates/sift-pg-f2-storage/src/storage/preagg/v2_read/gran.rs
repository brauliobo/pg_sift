use super::cells::{UnpackCellsIntoArgs, borrow_cell_span, span_unref, unpack_cells_into};
use super::{
    PREAGG_SPAN_BYTES, SIFT_SEC_BLOCK_SIZE, empty_preagg_gran, ensure_granule_dir_impl,
    sift_f2c_current_mem_ctx, sift_r3_chunk_ctx,
};
use crate::c::sift_host_free;
use crate::f2::consts::{F2C_PV_FILL, F2C_PV_READ_FILLED};
use crate::f2::storage::abi::base::{
    PG_MAX_ALLOC_SIZE, SIFT_SEC_FLAG_BLOCKED, sift_f2d_part_section,
};
use crate::f2::storage::common::{pg_alloc_cur, pg_alloc_in};
use crate::f2::storage::preagg::rollup::sift_preagg_rollup_fill;
use crate::f2::storage::preagg::soa::{SiftPreaggSoaTrySkipArgs, sift_preagg_soa_try_skip};
use crate::f2::storage::preagg::types::{
    SiftPreaggCubeDesc, SiftPreaggGroupHdr, SiftPreaggReadSpec,
};
use crate::f2::storage::preagg::v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggSpan, SIFT_PAG_WIRE_SOA, corrupt, gran_wire_range,
    is_byte_dir, layout_wire_cell_size, preagg_read_bytes, sec_within,
};
use crate::host::f2c_phase_visit;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_read_stats;
use core::ffi::c_int;
use core::mem::size_of;
use core::{ptr, slice};
use sift_f2_preagg::wire::{DimKind, SIFT_PREAGG_MAX_DIMS};
use sift_host::SiftError;
pub(super) fn gran_read_stored(
    rel: *mut sift_abi::HostRel,
    pp: &CPreaggPart,
    cube: c_int,
    g: u32,
    borrow: bool,
    spec: *const SiftPreaggReadSpec,
    out: &mut CPreaggGran,
) -> Result<(), SiftError> {
    unsafe {
        let layout = pp.wire_layout;
        let byte_dir = is_byte_dir(layout);
        let cd = &pp.cube[cube as usize];
        let r = &mut *pp.read.add(cube as usize);
        let wsize = u64::from(layout_wire_cell_size(cd, layout));
        let csize = cd.cell_size();
        if g >= pp.hdr.ngranules {
            return Err(corrupt("a granule number"));
        }
        let cur_cx = sift_f2c_current_mem_ctx().cast::<u8>();
        *out = empty_preagg_gran(rel, pp as *const _, cur_cx.cast(), g);
        ensure_granule_dir_impl(rel, pp, cd, r)?;
        let (from, to) = gran_wire_range(cd, layout, r.dir, g);
        let wlen = to.saturating_sub(from);
        out.ncells = if !byte_dir {
            *r.dir.add((g + 1) as usize) - *r.dir.add(g as usize)
        } else {
            0
        };
        let mlen = u64::from(out.ncells) * (csize as u64);
        if wlen as usize > PG_MAX_ALLOC_SIZE || (!byte_dir && mlen as usize > PG_MAX_ALLOC_SIZE) {
            return Err(corrupt("the cells of a granule"));
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_read_stats.gran_reads += 1;
        }
        if wlen == 0 {
            if borrow {
                out.borrowed = true;
            } else {
                out.cells = pg_alloc_cur(1, false)?.cast();
            }
            return Ok(());
        }
        let rspec = spec.cast::<SiftPreaggReadSpec>().as_ref();
        if let Some(sw) = rspec.map(|s| s.slice_wlen).filter(|p| !p.is_null()) {
            sw.write(wlen);
        }
        if let Some(s) = rspec.filter(|_| layout == SIFT_PAG_WIRE_SOA) {
            let (max_work, bmask) = (s.max_stored_work, s.bound_mask);
            if (max_work > 0.0 || bmask != 0) && (r.span.is_null() || from < r.from || to > r.to) {
                let mut peek = [0u8; 2048];
                let plen = (wlen as usize).min(peek.len());
                preagg_read_bytes(rel, pp, from, plen as u64, peek.as_mut_ptr())?;
                let (mut need, mut pruned, mut exceeded) = (0u32, false, false);
                let ok = sift_preagg_soa_try_skip(SiftPreaggSoaTrySkipArgs {
                    cd,
                    hdr_buf: peek.as_ptr(),
                    hdr_len: plen,
                    wlen,
                    spec: spec.cast(),
                    need_bytes_out: &mut need,
                    pruned_all_out: &mut pruned,
                    budget_exceeded_out: &mut exceeded,
                });
                if !ok {
                    return Err(corrupt("the cells of a granule"));
                }
                if need > 0 {
                    let mut dbuf = vec![0u8; need as usize];
                    preagg_read_bytes(rel, pp, from, u64::from(need), dbuf.as_mut_ptr())?;
                    let ok2 = sift_preagg_soa_try_skip(SiftPreaggSoaTrySkipArgs {
                        cd,
                        hdr_buf: dbuf.as_ptr(),
                        hdr_len: dbuf.len(),
                        wlen,
                        spec: spec.cast(),
                        need_bytes_out: &mut need,
                        pruned_all_out: &mut pruned,
                        budget_exceeded_out: &mut exceeded,
                    });
                    if !ok2 {
                        return Err(corrupt("the cells of a granule"));
                    }
                }
                if pruned || exceeded {
                    out.pruned_all = pruned;
                    out.borrowed = borrow;
                    if exceeded && !s.budget_exceeded.is_null() {
                        s.budget_exceeded.write(true);
                    }
                    return Ok(());
                }
                if plen as u64 == wlen {
                    if !unpack_cells_into(UnpackCellsIntoArgs {
                        pp,
                        cd,
                        r,
                        layout,
                        byte_dir,
                        borrow,
                        raw: &peek[..plen],
                        mlen: mlen as usize,
                        spec,
                        out,
                    })? {
                        return Err(corrupt("the cells of a granule"));
                    }
                    return Ok(());
                }
            }
        }
        if wlen > PREAGG_SPAN_BYTES {
            let mut raw = vec![0u8; wlen as usize];
            preagg_read_bytes(rel, pp, from, wlen, raw.as_mut_ptr())?;
            if !unpack_cells_into(UnpackCellsIntoArgs {
                pp,
                cd,
                r,
                layout,
                byte_dir,
                borrow,
                raw: &raw,
                mlen: mlen as usize,
                spec,
                out,
            })? {
                return Err(corrupt("the cells of a granule"));
            }
            return Ok(());
        }
        if from < r.from || to > r.to || r.span.is_null() {
            let mut end = to;
            let sec = sift_f2d_part_section(pp.part, pp.sec_tag);
            let mut span_cap = pp.sec_base + from + PREAGG_SPAN_BYTES;
            let is_blocked = !sec.is_null() && ((*sec).flags & SIFT_SEC_FLAG_BLOCKED) != 0;
            if is_blocked && end > from {
                let blk_end =
                    ((pp.sec_base + end - 1) / SIFT_SEC_BLOCK_SIZE + 1) * SIFT_SEC_BLOCK_SIZE;
                if blk_end < span_cap {
                    span_cap = blk_end;
                }
            }
            let need_span =
                r.span.is_null() || (*r.span).refs > 1 || (*r.span).cap < PREAGG_SPAN_BYTES;
            if need_span {
                span_unref(r.span);
                let read_cx = sift_r3_chunk_ctx(pp.read.cast());
                let raw = pg_alloc_in(
                    read_cx.cast(),
                    size_of::<CPreaggSpan>() + (PREAGG_SPAN_BYTES as usize),
                    false,
                )?
                .cast::<CPreaggSpan>();
                raw.write(CPreaggSpan {
                    refs: 1,
                    _pad: 0,
                    cap: PREAGG_SPAN_BYTES,
                    owned: ptr::null_mut(),
                });
                r.span = raw;
            }
            for j in (g + 2)..=pp.hdr.ngranules {
                let dir_j = *r.dir.add(j as usize);
                let next = cd.cells_off
                    + if !byte_dir {
                        u64::from(dir_j) * wsize
                    } else {
                        u64::from(dir_j)
                    };
                if next < end || pp.sec_base + next > span_cap || next > pp.sec_len {
                    break;
                }
                end = next;
            }
            let data_ptr = r.span.cast::<u8>().add(size_of::<CPreaggSpan>());
            preagg_read_bytes(rel, pp, from, end - from, data_ptr)?;
            r.from = from;
            r.to = end;
        }
        let raw_slice = slice::from_raw_parts(
            r.span
                .cast::<u8>()
                .add(size_of::<CPreaggSpan>() + (from - r.from) as usize),
            wlen as usize,
        );
        if !unpack_cells_into(UnpackCellsIntoArgs {
            pp,
            cd,
            r,
            layout,
            byte_dir,
            borrow,
            raw: raw_slice,
            mlen: mlen as usize,
            spec,
            out,
        })? {
            return Err(corrupt("the cells of a granule"));
        }
        Ok(())
    }
}
unsafe fn cell_matches_fill_spec(
    cd: &SiftPreaggCubeDesc,
    hdr: &SiftPreaggGroupHdr,
    spec: &SiftPreaggReadSpec,
) -> bool {
    unsafe {
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        for d in 0..nd {
            if (spec.bound_mask & (1u16 << d)) == 0 {
                continue;
            }
            let b = &spec.dim_bound[d];
            let is_null = ((hdr.dim_null_mask >> d) & 1) != 0;
            if b.require_null {
                if !is_null {
                    return false;
                }
                continue;
            }
            if is_null {
                if b.require_nonnull {
                    return false;
                }
                continue;
            }
            let k = hdr.keys[d];
            let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
            if b.has_lo
                && if uns {
                    (k as u64) < (b.lo as u64)
                } else {
                    k < b.lo
                }
            {
                return false;
            }
            if b.has_hi
                && if uns {
                    (k as u64) > (b.hi as u64)
                } else {
                    k > b.hi
                }
            {
                return false;
            }
            if b.nspans > 0 && !b.span_lo.is_null() && !b.span_hi.is_null() {
                let mut hit = false;
                for i in 0..usize::from(b.nspans) {
                    let slo = *b.span_lo.add(i);
                    let shi = *b.span_hi.add(i);
                    let ok = if uns {
                        (k as u64) >= (slo as u64) && (k as u64) <= (shi as u64)
                    } else {
                        k >= slo && k <= shi
                    };
                    if ok {
                        hit = true;
                        break;
                    }
                }
                if !hit {
                    return false;
                }
            }
        }
        true
    }
}
unsafe fn filter_cells_in_place(
    cd: &SiftPreaggCubeDesc,
    cells: *mut u8,
    ncells: u32,
    csize: usize,
    spec: &SiftPreaggReadSpec,
) -> u32 {
    if ncells == 0 || cells.is_null() || spec.bound_mask == 0 {
        return ncells;
    }
    unsafe {
        let mut w = 0usize;
        for i in 0..(ncells as usize) {
            let src = cells.add(i * csize);
            let hdr = &*src.cast::<SiftPreaggGroupHdr>();
            if cell_matches_fill_spec(cd, hdr, spec) {
                if w != i {
                    ptr::copy(src, cells.add(w * csize), csize);
                }
                w += 1;
            }
        }
        w as u32
    }
}
pub(super) fn gran_read_filled(
    rel: *mut sift_abi::HostRel,
    pp: &CPreaggPart,
    cube: c_int,
    g: u32,
    borrow: bool,
    spec: *const SiftPreaggReadSpec,
    out: &mut CPreaggGran,
) -> Result<(), SiftError> {
    unsafe {
        f2c_phase_visit(F2C_PV_READ_FILLED);
        let cd = &pp.cube[cube as usize];
        let csize = cd.cell_size();
        let rspec = spec.cast::<SiftPreaggReadSpec>().as_ref();
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let dim_limit_mask: u16 = if nd >= 16 { u16::MAX } else { (1u16 << nd) - 1 };
        let fill_bound_mask = rspec.map_or(0, |s| s.bound_mask & dim_limit_mask);
        let fill_spec = rspec
            .filter(|_| fill_bound_mask != 0)
            .map(|s| SiftPreaggReadSpec {
                dim_mask: u16::MAX,
                meas_mask: u16::MAX,
                dist_mask: u64::MAX,
                sketch_mask: u16::MAX,
                need_bins: true,
                need_fact: true,
                soa_only: false,
                bound_mask: fill_bound_mask,
                dim_bound: s.dim_bound,
                max_stored_work: 0.0,
                cell_work: 0.0,
                budget_exceeded: ptr::null_mut(),
                slice_wlen: ptr::null_mut(),
                budget_work: ptr::null_mut(),
                budget_all_blocks: ptr::null_mut(),
            });
        let fill_spec_ptr = fill_spec
            .as_ref()
            .map_or(ptr::null(), |s| s as *const SiftPreaggReadSpec);

        let mut stored = *out;
        gran_read_stored(rel, pp, cube, g, false, fill_spec_ptr, &mut stored)?;
        *out = stored;
        if fill_spec_ptr.is_null() && stored.ncells == 0 {
            return Ok(());
        }
        let mut full = *out;
        gran_read_stored(rel, pp, 0, g, false, fill_spec_ptr, &mut full)?;
        if let Some(sw) = rspec.map(|s| s.slice_wlen).filter(|p| !p.is_null()) {
            let (mut wl1, mut wl0) = (0u64, 0u64);
            if g < pp.hdr.ngranules {
                let r1 = &mut *pp.read.add(cube as usize);
                ensure_granule_dir_impl(rel, pp, &pp.cube[cube as usize], r1)?;
                let (a1, b1) =
                    gran_wire_range(&pp.cube[cube as usize], pp.wire_layout, r1.dir, g);
                wl1 = b1.saturating_sub(a1);
                let r0 = &mut *pp.read;
                ensure_granule_dir_impl(rel, pp, &pp.cube[0], r0)?;
                let (a0, b0) = gran_wire_range(&pp.cube[0], pp.wire_layout, r0.dir, g);
                wl0 = b0.saturating_sub(a0);
            }
            sw.write(wl1 + wl0);
        }
        // SoA pruning is block-level, and cube 0 / cube k have independent block
        // boundaries. Filter both halves in-place against `fill_spec` so every
        // remaining multi-child group in `full` is guaranteed to exist in `stored`.
        if let Some(fs) = fill_spec.as_ref() {
            stored.ncells =
                filter_cells_in_place(cd, stored.cells.cast(), stored.ncells, csize, fs);
            full.ncells = filter_cells_in_place(cd, full.cells.cast(), full.ncells, csize, fs);
            out.ncells = stored.ncells;
        }
        if stored.ncells == 0 && full.ncells == 0 {
            if !full.cells.is_null() {
                sift_host_free(full.cells);
            }
            if !stored.cells.is_null() {
                sift_host_free(stored.cells);
            }
            out.ncells = 0;
            out.cells = ptr::null_mut();
            out.pruned_all = stored.pruned_all && full.pruned_all;
            out.borrowed = borrow;
            return Ok(());
        }
        if full.ncells == 0 {
            if !full.cells.is_null() {
                sift_host_free(full.cells);
            }
            out.pruned_all = false;
            return Ok(());
        }
        let total_bytes = ((full.ncells + stored.ncells) as usize) * csize;
        let cells = if borrow {
            let (read_cx, rcube) = (
                sift_r3_chunk_ctx(pp.read.cast()),
                &mut *pp.read.add(cube as usize),
            );
            borrow_cell_span(rcube, read_cx.cast(), total_bytes, &mut out.span)?
        } else {
            pg_alloc_cur(total_bytes, false)?
        };
        f2c_phase_visit(F2C_PV_FILL);
        let merged = sift_preagg_rollup_fill(
            cd,
            full.cells.cast(),
            full.ncells,
            stored.cells.cast(),
            stored.ncells,
            cells,
        );
        if !full.cells.is_null() {
            sift_host_free(full.cells);
        }
        if !stored.cells.is_null() {
            sift_host_free(stored.cells);
        }
        if merged == u32::MAX {
            return Err(corrupt("the cells of a granule of a rollup"));
        }
        out.ncells = merged;
        out.cells = cells.cast();
        out.borrowed = borrow;
        out.pruned_all = false;
        Ok(())
    }
}
pub(super) fn dist_span_read_impl(
    rel: *mut sift_abi::HostRel,
    pp: &CPreaggPart,
    off: u64,
    len: u64,
) -> Result<*mut u8, SiftError> {
    if len == 0 {
        return Ok(ptr::null_mut());
    }
    if pp.hdr.dist_off == 0
        || !sec_within(pp.hdr.dist_off, off, len, pp.sec_len)
        || (len as usize) > PG_MAX_ALLOC_SIZE
    {
        return Err(corrupt("a set of distinct values"));
    }
    let out = pg_alloc_cur(len as usize, false)?;
    preagg_read_bytes(rel, pp, pp.hdr.dist_off + off, len, out)?;
    Ok(out)
}
