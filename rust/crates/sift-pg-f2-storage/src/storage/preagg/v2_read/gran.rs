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
use crate::f2::storage::preagg::types::SiftPreaggReadSpec;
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
        let mut stored = *out;
        gran_read_stored(rel, pp, cube, g, false, ptr::null(), &mut stored)?;
        *out = stored;
        if stored.ncells == 0 {
            return Ok(());
        }
        let mut full = *out;
        gran_read_stored(rel, pp, 0, g, false, ptr::null(), &mut full)?;
        let rspec = spec.cast::<SiftPreaggReadSpec>().as_ref();
        if let Some(sw) = rspec.map(|s| s.slice_wlen).filter(|p| !p.is_null()) {
            let (mut wl1, mut wl0) = (0u64, 0u64);
            if g < pp.hdr.ngranules {
                {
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
            }
            sw.write(wl1 + wl0);
        }
        if full.ncells == 0 {
            sift_host_free(full.cells);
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
        sift_host_free(full.cells);
        sift_host_free(stored.cells);
        if merged == u32::MAX {
            return Err(corrupt("the cells of a granule of a rollup"));
        }
        out.ncells = merged;
        out.cells = cells.cast();
        out.borrowed = borrow;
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
