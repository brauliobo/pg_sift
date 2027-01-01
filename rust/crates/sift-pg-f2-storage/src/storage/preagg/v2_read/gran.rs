use super::cells::{UnpackPlannedSoaArgs, borrow_cell_span, span_unref, unpack_cells_into, unpack_planned_soa_into};
use super::{PREAGG_SPAN_BYTES, SIFT_SEC_BLOCK_SIZE, empty_preagg_gran, granule_dir};
use crate::c::sift_host_free;
use crate::f2::consts::{F2C_PV_FILL, F2C_PV_READ_FILLED};
use crate::f2::storage::abi::base::{PG_MAX_ALLOC_SIZE, SIFT_SEC_FLAG_BLOCKED, sift_f2d_part_section};
use crate::f2::storage::common::{pg_alloc_cur, pg_alloc_in};
use crate::f2::storage::part::sec_comp::try_with_part_sec_slice;
use crate::f2::storage::preagg::rollup::sift_preagg_rollup_fill;
use crate::f2::storage::preagg::types::{
    SiftPreaggCubeDesc, SiftPreaggGroupHdr, SiftPreaggReadSpec, read_spec_to_rust,
};
use crate::f2::storage::preagg::v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggSpan, SIFT_PAG_WIRE_SOA, corrupt, gran_wire_range, is_byte_dir,
    layout_wire_cell_size, preagg_read_bytes,
};
#[cfg(feature = "testing")]
use crate::host::sift_preagg_read_stats;
use core::cell::Cell;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::soa::prune::{SoaSkipPlan, soa_plan_blocks};
use sift_f2_preagg::wire::{DimKind, SIFT_PREAGG_MAX_DIMS};
use sift_host::SiftError;

const SELECTIVE_COALESCE_GAP: u64 = 8192;
const GRAN_SCRATCH_SHRINK_CAP: usize = 256 * 1024;
const INLINE_BLOCK_SLICES: usize = 32;

enum BlockBufLoc {
    InHdr(usize, usize),
    InCompact(usize, usize, usize),
}

#[derive(Default)]
struct GranReadScratch {
    dbuf: Vec<u8>,
    compact: Vec<u8>,
    raw: Vec<u8>,
    ranges: Vec<(u64, u64, usize)>,
    locs: Vec<BlockBufLoc>,
}

sift_pg_base::pg_backend_local! {
    static GRAN_READ_SCRATCH: Cell<GranReadScratch> = const {
        Cell::new(GranReadScratch {
            dbuf: Vec::new(),
            compact: Vec::new(),
            raw: Vec::new(),
            ranges: Vec::new(),
            locs: Vec::new(),
        })
    };
}

struct GranScratchGuard(GranReadScratch);

impl GranScratchGuard {
    #[inline]
    fn take() -> Self {
        Self(GRAN_READ_SCRATCH.with(Cell::take))
    }
}

impl Drop for GranScratchGuard {
    fn drop(&mut self) {
        let mut s = core::mem::take(&mut self.0);
        if s.dbuf.capacity() > GRAN_SCRATCH_SHRINK_CAP {
            s.dbuf = Vec::new();
        }
        if s.compact.capacity() > GRAN_SCRATCH_SHRINK_CAP {
            s.compact = Vec::new();
        }
        if s.raw.capacity() > GRAN_SCRATCH_SHRINK_CAP {
            s.raw = Vec::new();
        }
        if s.ranges.capacity() > 1024 {
            s.ranges = Vec::new();
        }
        if s.locs.capacity() > 1024 {
            s.locs = Vec::new();
        }
        GRAN_READ_SCRATCH.with(|slot| slot.set(s));
    }
}

#[inline]
fn ensure_scratch_len(buf: &mut Vec<u8>, len: usize) -> &mut [u8] {
    if buf.len() < len {
        buf.resize(len, 0);
    }
    &mut buf[..len]
}

struct ReadPlannedSoaArgs<'a> {
    rel: *mut sift_abi::HostRel,
    pp: &'a CPreaggPart,
    cd: &'a SiftPreaggCubeDesc,
    r: &'a mut super::super::v2_wire::CPreaggRead,
    from: u64,
    hdr_slice: &'a [u8],
    plan: &'a SoaSkipPlan,
    r_spec: &'a sift_f2_preagg::soa::prune::PreaggReadSpec,
    c_spec: &'a SiftPreaggReadSpec,
    borrow: bool,
    out: &'a mut CPreaggGran,
}

fn finish_plan_verdict(s: &SiftPreaggReadSpec, plan: &SoaSkipPlan, borrow: bool, out: &mut CPreaggGran) -> bool {
    unsafe {
        if plan.verdict.budget_exceeded {
            s.report_budget(plan.verdict.budget_work, plan.verdict.budget_all_blocks);
        }
        if plan.verdict.pruned_all || plan.verdict.budget_exceeded {
            out.pruned_all = plan.verdict.pruned_all;
            out.borrowed = borrow;
            if plan.verdict.budget_exceeded && !s.budget_exceeded.is_null() {
                s.budget_exceeded.write(true);
            }
            return true;
        }
        false
    }
}

fn dispatch_planned_blocks<'a>(
    pp: &CPreaggPart,
    cd: &SiftPreaggCubeDesc,
    r: &mut super::super::v2_wire::CPreaggRead,
    borrow: bool,
    plan: &SoaSkipPlan,
    r_spec: &sift_f2_preagg::soa::prune::PreaggReadSpec,
    c_spec: &SiftPreaggReadSpec,
    out: &mut CPreaggGran,
    n: usize,
    mut slice_at: impl FnMut(usize) -> Result<&'a [u8], SiftError>,
) -> Result<(), SiftError> {
    let ok = if n <= INLINE_BLOCK_SLICES {
        let mut stack_slices: [&[u8]; INLINE_BLOCK_SLICES] = [&[]; INLINE_BLOCK_SLICES];
        for (i, slot) in stack_slices[..n].iter_mut().enumerate() {
            *slot = slice_at(i)?;
        }
        unpack_planned_soa_into(UnpackPlannedSoaArgs {
            pp,
            cd,
            r,
            borrow,
            plan,
            blocks: &stack_slices[..n],
            r_spec,
            c_spec,
            out,
        })?
    } else {
        let mut blk_slices: Vec<&[u8]> = Vec::with_capacity(n);
        for i in 0..n {
            blk_slices.push(slice_at(i)?);
        }
        unpack_planned_soa_into(UnpackPlannedSoaArgs {
            pp,
            cd,
            r,
            borrow,
            plan,
            blocks: &blk_slices,
            r_spec,
            c_spec,
            out,
        })?
    };
    if !ok {
        return Err(corrupt("the cells of a granule"));
    }
    Ok(())
}

fn unpack_planned_from_full_slice(
    pp: &CPreaggPart,
    cd: &SiftPreaggCubeDesc,
    r: &mut super::super::v2_wire::CPreaggRead,
    raw_slice: &[u8],
    plan: &SoaSkipPlan,
    r_spec: &sift_f2_preagg::soa::prune::PreaggReadSpec,
    c_spec: &SiftPreaggReadSpec,
    borrow: bool,
    out: &mut CPreaggGran,
) -> Result<(), SiftError> {
    let payload_off = plan.payload_off as usize;
    dispatch_planned_blocks(pp, cd, r, borrow, plan, r_spec, c_spec, out, plan.kept_blocks.len(), |i| {
        let kb = &plan.kept_blocks[i];
        let s = payload_off + kb.block_off as usize;
        let e = s + kb.block_len as usize;
        if e > raw_slice.len() {
            return Err(corrupt("the cells of a granule"));
        }
        Ok(&raw_slice[s..e])
    })
}

unsafe fn read_planned_soa_blocks(
    ReadPlannedSoaArgs { rel, pp, cd, r, from, hdr_slice, plan, r_spec, c_spec, borrow, out }: ReadPlannedSoaArgs<'_>,
    scratch: &mut GranReadScratch,
) -> Result<(), SiftError> {
    let payload_off = u64::from(plan.payload_off);
    let have_len = hdr_slice.len() as u64;
    scratch.ranges.clear();
    scratch.locs.clear();
    scratch.locs.reserve(plan.kept_blocks.len());
    for kb in &plan.kept_blocks {
        let g_start = payload_off + u64::from(kb.block_off);
        let g_end = g_start + u64::from(kb.block_len);
        if g_end <= have_len {
            scratch.locs.push(BlockBufLoc::InHdr(g_start as usize, g_end as usize));
            continue;
        }
        if let Some(last) = scratch.ranges.last_mut()
            && g_start >= last.0
            && g_start <= last.1.saturating_add(SELECTIVE_COALESCE_GAP)
        {
            if g_end > last.1 {
                last.1 = g_end;
            }
            let r_idx = scratch.ranges.len() - 1;
            let rel_off = (g_start - scratch.ranges[r_idx].0) as usize;
            scratch.locs.push(BlockBufLoc::InCompact(r_idx, rel_off, kb.block_len as usize));
        } else {
            let r_idx = scratch.ranges.len();
            scratch.ranges.push((g_start, g_end, 0));
            scratch.locs.push(BlockBufLoc::InCompact(r_idx, 0, kb.block_len as usize));
        }
    }
    let mut total_buf = 0usize;
    for r_ent in &mut scratch.ranges {
        r_ent.2 = total_buf;
        total_buf += (r_ent.1 - r_ent.0) as usize;
    }
    let compact = ensure_scratch_len(&mut scratch.compact, total_buf);
    for &(r_start, r_end, buf_off) in &scratch.ranges {
        if r_start < have_len {
            let copy_len = (have_len - r_start) as usize;
            compact[buf_off..buf_off + copy_len].copy_from_slice(&hdr_slice[r_start as usize..have_len as usize]);
            let rem = r_end - have_len;
            if rem > 0 {
                preagg_read_bytes(
                    unsafe { &*rel },
                    pp,
                    from + have_len,
                    &mut compact[buf_off + copy_len..buf_off + copy_len + rem as usize],
                )?;
            }
        } else {
            preagg_read_bytes(
                unsafe { &*rel },
                pp,
                from + r_start,
                &mut compact[buf_off..buf_off + (r_end - r_start) as usize],
            )?;
        }
    }
    let ranges = &scratch.ranges;
    let locs = &scratch.locs;
    dispatch_planned_blocks(pp, cd, r, borrow, plan, r_spec, c_spec, out, locs.len(), |i| {
        Ok(match locs[i] {
            BlockBufLoc::InHdr(s, e) => &hdr_slice[s..e],
            BlockBufLoc::InCompact(r_idx, rel_off, len) => {
                let base = ranges[r_idx].2 + rel_off;
                &compact[base..base + len]
            }
        })
    })
}
pub(super) fn gran_read_stored(
    rel: &sift_abi::HostRel,
    pp: &CPreaggPart,
    cube: c_int,
    g: u32,
    borrow: bool,
    spec: Option<&SiftPreaggReadSpec>,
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
        let cur_cx = &*(crate::host::bindings().preagg.sift_f2c_current_mem_ctx)();
        *out = empty_preagg_gran(rel, pp, Some(cur_cx), g);
        let dir = granule_dir(rel, pp, cd, r)?;
        let (from, to) = gran_wire_range(cd, layout, dir, g);
        let wlen = to.saturating_sub(from);
        out.ncells = if !byte_dir { dir[g as usize + 1] - dir[g as usize] } else { 0 };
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
        let rspec = spec;
        if let Some(sw) = rspec.map(|s| s.slice_wlen).filter(|p| !p.is_null()) {
            sw.write(wlen);
        }
        if try_with_part_sec_slice(
            rel,
            sift_pg_col::host::types::OpenPart::borrow(pp.part).map(crate::storage::abi::PartViewRef::from)?,
            pp.sec_tag,
            pp.sec_base + from,
            wlen,
            |raw_slice| {
                if let Some(s) =
                    rspec.filter(|s| layout == SIFT_PAG_WIRE_SOA && (s.max_stored_work > 0.0 || s.bound_mask != 0))
                {
                    let r_spec = read_spec_to_rust(s);
                    let plan =
                        soa_plan_blocks(cd, raw_slice, wlen, &r_spec).map_err(|_| corrupt("the cells of a granule"))?;
                    if finish_plan_verdict(s, &plan, borrow, out) {
                        return Ok(());
                    }
                    if !plan.kept_blocks.is_empty() {
                        return unpack_planned_from_full_slice(pp, cd, r, raw_slice, &plan, &r_spec, s, borrow, out);
                    }
                }
                if !unpack_cells_into(pp, cd, r, layout, byte_dir, borrow, raw_slice, mlen as usize, spec, out)? {
                    return Err(corrupt("the cells of a granule"));
                }
                Ok(())
            },
        )?
        .is_some()
        {
            return Ok(());
        }
        if let Some(s) = rspec.filter(|_| layout == SIFT_PAG_WIRE_SOA) {
            let (max_work, bmask) = (s.max_stored_work, s.bound_mask);
            if (max_work > 0.0 || bmask != 0) && (r.span.is_null() || from < r.from || to > r.to) {
                let mut scratch = GranScratchGuard::take();
                let mut peek = [0u8; 2048];
                let plen = (wlen as usize).min(peek.len());
                preagg_read_bytes(rel, pp, from, &mut peek[..plen])?;
                let r_spec = read_spec_to_rust(s);
                let mut plan =
                    soa_plan_blocks(cd, &peek[..plen], wlen, &r_spec).map_err(|_| corrupt("the cells of a granule"))?;
                let mut dbuf_len = 0usize;
                if plan.verdict.need_bytes > 0 {
                    let need = plan.verdict.need_bytes as usize;
                    let dbuf = ensure_scratch_len(&mut scratch.0.dbuf, need);
                    dbuf[..plen].copy_from_slice(&peek[..plen]);
                    if need > plen {
                        preagg_read_bytes(rel, pp, from + plen as u64, &mut dbuf[plen..need])?;
                    }
                    dbuf_len = need;
                    plan = soa_plan_blocks(cd, dbuf, wlen, &r_spec).map_err(|_| corrupt("the cells of a granule"))?;
                }
                if finish_plan_verdict(s, &plan, borrow, out) {
                    return Ok(());
                }
                if !plan.kept_blocks.is_empty() {
                    let hdr_len = if dbuf_len == 0 { plen } else { dbuf_len };
                    let all_in_hdr = plan.kept_blocks.iter().all(|kb| {
                        u64::from(plan.payload_off) + u64::from(kb.block_off) + u64::from(kb.block_len)
                            <= hdr_len as u64
                    });
                    let has_pruned = plan.kept_blocks.len() < plan.verdict.blocks_total as usize;
                    let is_seq_small = wlen <= PREAGG_SPAN_BYTES && r.to > 0 && from == r.to;
                    if wlen > PREAGG_SPAN_BYTES || all_in_hdr || has_pruned || !is_seq_small {
                        let hdr_slice = if dbuf_len == 0 {
                            &peek[..plen]
                        } else {
                            // `read_planned_soa_blocks` does not touch `scratch.0.dbuf`.
                            sift_pg_base::guard::opt_slice(scratch.0.dbuf.as_ptr(), dbuf_len)
                        };
                        read_planned_soa_blocks(
                            ReadPlannedSoaArgs {
                                rel: rel.as_ptr(),
                                pp,
                                cd,
                                r,
                                from,
                                hdr_slice,
                                plan: &plan,
                                r_spec: &r_spec,
                                c_spec: s,
                                borrow,
                                out,
                            },
                            &mut scratch.0,
                        )?;
                        return Ok(());
                    }
                }
                if plen as u64 == wlen {
                    if !unpack_cells_into(pp, cd, r, layout, byte_dir, borrow, &peek[..plen], mlen as usize, spec, out)?
                    {
                        return Err(corrupt("the cells of a granule"));
                    }
                    return Ok(());
                }
            }
        }
        if wlen > PREAGG_SPAN_BYTES {
            let mut scratch = GranScratchGuard::take();
            let raw = ensure_scratch_len(&mut scratch.0.raw, wlen as usize);
            preagg_read_bytes(rel, pp, from, raw)?;
            if !unpack_cells_into(pp, cd, r, layout, byte_dir, borrow, raw, mlen as usize, spec, out)? {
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
                let blk_end = ((pp.sec_base + end - 1) / SIFT_SEC_BLOCK_SIZE + 1) * SIFT_SEC_BLOCK_SIZE;
                if blk_end < span_cap {
                    span_cap = blk_end;
                }
            }
            let need_span = r.span.is_null() || (*r.span).refs > 1 || (*r.span).cap < PREAGG_SPAN_BYTES;
            if need_span {
                span_unref(r.span.as_mut());
                r.span = ptr::null_mut();
                r.from = 0;
                r.to = 0;
                let read_cx = pp.read_context();
                let raw =
                    pg_alloc_in(read_cx.as_ptr(), size_of::<CPreaggSpan>() + (PREAGG_SPAN_BYTES as usize), false)?
                        .cast::<CPreaggSpan>();
                raw.write(CPreaggSpan { refs: 1, _pad: 0, cap: PREAGG_SPAN_BYTES, owned: ptr::null_mut() });
                r.span = raw;
            }
            if r.to > 0 && from == r.to {
                for j in (g + 2)..=pp.hdr.ngranules {
                    let dir_j = dir[j as usize];
                    let next = cd.cells_off + if !byte_dir { u64::from(dir_j) * wsize } else { u64::from(dir_j) };
                    if next < end || pp.sec_base + next > span_cap || next > pp.sec_len {
                        break;
                    }
                    end = next;
                }
            }
            r.from = 0;
            r.to = 0;
            let data_ptr = r.span.cast::<u8>().add(size_of::<CPreaggSpan>());
            preagg_read_bytes(rel, pp, from, sift_pg_base::guard::opt_slice_mut(data_ptr, (end - from) as usize))?;
            r.from = from;
            r.to = end;
        }
        let raw_slice = sift_pg_base::guard::opt_slice(
            r.span.cast::<u8>().add(size_of::<CPreaggSpan>() + (from - r.from) as usize),
            wlen as usize,
        );
        if !unpack_cells_into(pp, cd, r, layout, byte_dir, borrow, raw_slice, mlen as usize, spec, out)? {
            return Err(corrupt("the cells of a granule"));
        }
        Ok(())
    }
}
unsafe fn cell_matches_fill_spec(cd: &SiftPreaggCubeDesc, hdr: &SiftPreaggGroupHdr, spec: &SiftPreaggReadSpec) -> bool {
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
            if b.has_lo && if uns { (k as u64) < (b.lo as u64) } else { k < b.lo } {
                return false;
            }
            if b.has_hi && if uns { (k as u64) > (b.hi as u64) } else { k > b.hi } {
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
    gran: &mut CPreaggGran,
    csize: usize,
    spec: &SiftPreaggReadSpec,
) -> u32 {
    let ncells = gran.ncells;
    let cells = gran.cells.cast::<u8>();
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
    rel: &sift_abi::HostRel,
    pp: &CPreaggPart,
    cube: c_int,
    g: u32,
    borrow: bool,
    spec: Option<&SiftPreaggReadSpec>,
    out: &mut CPreaggGran,
) -> Result<(), SiftError> {
    unsafe {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_READ_FILLED);
        let cd = &pp.cube[cube as usize];
        let csize = cd.cell_size();
        let rspec = spec;
        let nd = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let dim_limit_mask: u16 = if nd >= 16 { u16::MAX } else { (1u16 << nd) - 1 };
        let fill_bound_mask = rspec.map_or(0, |s| s.bound_mask & dim_limit_mask);
        let fill_spec = rspec.filter(|_| fill_bound_mask != 0).map(|s| SiftPreaggReadSpec {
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

        let mut stored = *out;
        gran_read_stored(rel, pp, cube, g, false, fill_spec.as_ref(), &mut stored)?;
        *out = stored;
        if fill_spec.is_none() && stored.ncells == 0 {
            return Ok(());
        }
        let mut full = *out;
        gran_read_stored(rel, pp, 0, g, false, fill_spec.as_ref(), &mut full)?;
        if let Some(sw) = rspec.map(|s| s.slice_wlen).filter(|p| !p.is_null()) {
            let (mut wl1, mut wl0) = (0u64, 0u64);
            if g < pp.hdr.ngranules {
                let dir1 = granule_dir(rel, pp, &pp.cube[cube as usize], &mut *pp.read.add(cube as usize))?;
                let (a1, b1) = gran_wire_range(&pp.cube[cube as usize], pp.wire_layout, dir1, g);
                wl1 = b1.saturating_sub(a1);
                let dir0 = granule_dir(rel, pp, &pp.cube[0], &mut *pp.read)?;
                let (a0, b0) = gran_wire_range(&pp.cube[0], pp.wire_layout, dir0, g);
                wl0 = b0.saturating_sub(a0);
            }
            sw.write(wl1 + wl0);
        }
        // SoA pruning is block-level, and cube 0 / cube k have independent block
        // boundaries. Filter both halves in-place against `fill_spec` so every
        // remaining multi-child group in `full` is guaranteed to exist in `stored`.
        if let Some(fs) = fill_spec.as_ref() {
            stored.ncells = filter_cells_in_place(cd, &mut stored, csize, fs);
            full.ncells = filter_cells_in_place(cd, &mut full, csize, fs);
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
            out.span = ptr::null_mut();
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
            let (read_cx, rcube) = (pp.read_context(), &mut *pp.read.add(cube as usize));
            borrow_cell_span(rcube, read_cx, total_bytes, out)?
        } else {
            crate::host::HostBytes::zeroed(total_bytes)?.leak()
        };
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_FILL);
        let merged = sift_preagg_rollup_fill(
            cd,
            sift_pg_base::guard::opt_slice(full.cells.cast(), full.ncells as usize * csize),
            sift_pg_base::guard::opt_slice(stored.cells.cast(), stored.ncells as usize * csize),
            cells,
        );
        if !full.cells.is_null() {
            sift_host_free(full.cells);
        }
        if !stored.cells.is_null() {
            sift_host_free(stored.cells);
        }
        if merged == u32::MAX {
            out.ncells = 0;
            out.cells = ptr::null_mut();
            out.span = ptr::null_mut();
            return Err(corrupt("the cells of a granule of a rollup"));
        }
        out.ncells = merged;
        out.cells = cells.as_mut_ptr().cast();
        out.borrowed = borrow;
        out.pruned_all = false;
        Ok(())
    }
}
