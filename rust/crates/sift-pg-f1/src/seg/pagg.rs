use crate::abi::F1SchemaView;
use crate::abi::bm::{PAGG_MAGIC, SIFT_SEC_DICTIDX, SetsHeaderC, SetsLeafC, SuperHeaderC};
use crate::common::align8;
use crate::core::wide::SiftW128C;
use crate::pagg::read::sift_cpagg_elem_cube;
use crate::pagg::types::SiftCAggC;
use crate::seg::blob::{Blob, BlobSection};
use crate::seg::pagg_super::{SuperPart, super_blob, super_count};
use crate::seg::segment::Segment;
use crate::seg::zone_prune::leaf_zones;
use crate::seg::{PaggHeader, UnitBlobs, as_cells, seg_corrupt, u32_pair};
use crate::table::col::api::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR, SiftColDef};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
#[inline]
pub(crate) fn zone_block_size(def: &SiftColDef, nsb: u32) -> usize {
    let n = nsb as usize;
    align8(n * (3 * size_of::<u64>() + 3 * size_of::<u32>()))
        + if def.store == SIFT_COLS_STR { n * 4 * size_of::<u64>() } else { 0 }
}
#[inline]
pub(crate) fn lagg_block_size(nsb: u32) -> usize {
    align8((nsb as usize) * (4 * size_of::<u64>() + size_of::<u32>()))
}
pub fn seg_within(room: u64, off: u64, a: u64, b: u64) -> bool {
    off <= room && a <= room - off && b <= room - off - a
}
fn zones_end(seg: Segment<'_>) -> usize {
    let columns = seg.columns();
    let head = align8(2 * size_of::<u32>() + columns.len() * size_of::<u64>());
    head + columns.iter().map(|def| zone_block_size(def, seg.nsb)).sum::<usize>()
}
/// Where the pre-aggregates start in the stream, once their header was read.
pub(crate) fn pagg_start(seg: Segment<'_>) -> u64 {
    seg.section(SIFT_SEC_DICTIDX).off + seg.state().pagg_end.get() as u64
}
pub(crate) fn seg_pagg_header_impl(seg: Segment<'_>) -> Result<PaggHeader<'_>, SiftError> {
    if let Some(header) = seg.state().pagg.get() {
        return Ok(header);
    }
    let sec = seg.section(SIFT_SEC_DICTIDX);
    let ncols = seg.columns().len();
    let ver = sift_f1_store::f1_preagg::pagg_version_for_minor(seg.entry.format);
    let end = zones_end(seg);
    let hsz = sift_f1_store::f1_preagg::pagg_hdr_size(ver, ncols);
    if (end as u64) + (hsz as u64) > sec.len {
        return Err(super::segment_damage(
            seg,
            format!("The ZONES section holds {} bytes, no room for the pre-aggregates after {end}.", sec.len),
        ));
    }
    let words = seg.memory().alloc_zeroed_slice::<u64>(hsz / 8)?;
    seg.read(sec.off + (end as u64), words)?;
    let hr = PaggHeader::of(words).ok_or_else(|| seg_corrupt("The header of the pre-aggregates is cut off."))?;
    if hr.magic != PAGG_MAGIC || hr.version != ver || hr.ncols != (ncols as u32) || hr.nsb != seg.nsb {
        return Err(super::segment_damage(
            seg,
            format!(
                "The pre-aggregates start with 0x{:08x}, version {}, {} leaves, {} units; a segment of column format 1.{} has version {ver}.",
                hr.magic, hr.version, hr.ncols, hr.nsb, seg.entry.format
            ),
        ));
    }
    let room = sec.len - (end as u64);
    let lb_sz = lagg_block_size(seg.nsb) as u64;
    let dir_sz = u64::from(seg.nsb + 1) * 8;
    for c in 0..ncols {
        let loff = hr.lagg_off(c);
        if !loff.is_multiple_of(8) || (loff != 0 && !seg_within(room, loff, lb_sz, 0)) {
            return Err(super::segment_damage(seg, format!("The sums of leaf {c} lie outside the section.")));
        }
    }
    if hr.cubedir_off != 0
        && (!hr.cubedir_off.is_multiple_of(8) || !seg_within(room, hr.cubedir_off, dir_sz, hr.cube_bytes))
    {
        return Err(super::segment_damage(
            seg,
            format!("The cubes ({} bytes at {}) lie outside the section.", hr.cube_bytes, hr.cubedir_off),
        ));
    }
    let check_sub = |slot: usize, dir_extra: u64, min_bytes: u64, label: &str| -> Result<(), SiftError> {
        let (off, bytes) = (hr.lagg_off(slot), hr.lagg_off(slot + 1));
        if off != 0 && (!off.is_multiple_of(8) || bytes < min_bytes || !seg_within(room, off, dir_extra, bytes)) {
            return Err(super::segment_damage(
                seg,
                format!("The {label} ({bytes} bytes at {off}) lie outside the section."),
            ));
        }
        Ok(())
    };
    let sets_min = (size_of::<SetsHeaderC>() + size_of::<SetsLeafC>()) as u64;
    if ver > 1 {
        check_sub(ncols, dir_sz, 0, "element cubes")?;
    }
    if ver > 2 {
        check_sub(ncols + 2, 0, sets_min, "small-set summaries")?;
    }
    if ver > 3 {
        check_sub(ncols + 4, 0, size_of::<SuperHeaderC>() as u64, "superunit block")?;
        let (off, bytes) = (hr.lagg_off(ncols + 4), hr.lagg_off(ncols + 5));
        if off == 0 && bytes != 0 {
            return Err(super::segment_damage(seg, format!("The superunit block has {bytes} bytes and no offset.")));
        }
    }
    if ver > 4 {
        check_sub(ncols + 6, 0, sets_min, "sorted runs")?;
    }
    if ver > 5 {
        check_sub(ncols + 8, dir_sz, 0, "exception cubes")?;
        check_sub(ncols + 10, dir_sz, 0, "exception element blobs")?;
    }
    if ver > 6 {
        check_sub(ncols + 12, 0, sets_min, "sketches")?;
    }
    if ver > 7 {
        check_sub(ncols + 14, 0, 8, "key tables")?;
    }
    let pv = seg.state();
    pv.pagg_end.set(end);
    pv.pagg.set(Some(hr));
    pv.lagg.set(as_cells(seg.memory().alloc_slice(&vec![None; ncols])?));
    Ok(hr)
}
/// The cube of unit `u`, empty when there is none.
pub(crate) fn unit_cube(seg: Segment<'_>, u: u32) -> Result<Blob<'_>, SiftError> {
    let h = seg_pagg_header_impl(seg)?;
    let section = BlobSection { count: seg.nsb, dir_off: h.cubedir_off, bytes: h.cube_bytes };
    section.blob(seg, u, &seg.state().cube)
}
/// Blob `u` of the section whose offset is word `slot` behind the sums of the leaves, since `version`.
fn later_blob<'s>(
    seg: Segment<'s>,
    u: u32,
    version: u32,
    slot: usize,
    kept: &'s UnitBlobs<'s>,
) -> Result<Blob<'s>, SiftError> {
    let h = seg_pagg_header_impl(seg)?;
    if h.version < version {
        return Ok(Blob::empty(&kept.room));
    }
    let at = h.ncols as usize + slot;
    let section = BlobSection { count: seg.nsb, dir_off: h.lagg_off(at), bytes: h.lagg_off(at + 1) };
    section.blob(seg, u, kept)
}
/// The element cubes of unit `u`.
pub(crate) fn unit_ecube(seg: Segment<'_>, u: u32) -> Result<Blob<'_>, SiftError> {
    later_blob(seg, u, 2, 0, &seg.state().ecube)
}
/// The exception cube of unit `u`.
pub(crate) fn unit_xcube(seg: Segment<'_>, u: u32) -> Result<Blob<'_>, SiftError> {
    later_blob(seg, u, 6, 8, &seg.state().xcube)
}
/// The exception element cubes of unit `u`.
pub(crate) fn unit_xecube(seg: Segment<'_>, u: u32) -> Result<Blob<'_>, SiftError> {
    later_blob(seg, u, 6, 10, &seg.state().xecube)
}
/// The element cube of `list` in unit `u`, null when there is none: good until the next element cubes are read.
pub(crate) fn unit_rollup(seg: Segment<'_>, u: u32, list: c_int) -> Result<(*const u8, u32), SiftError> {
    let cubes = unit_ecube(seg, u)?;
    if cubes.is_empty() {
        return Ok((ptr::null(), 0));
    }
    let mut len = 0u32;
    // SAFETY: an open segment has its schema.
    let rollup =
        unsafe { sift_cpagg_elem_cube(F1SchemaView::from_ptr(seg.schema), &cubes, cubes.len() as u32, list, &mut len) };
    if len == u32::MAX {
        return Err(seg_corrupt(format!("The rollups of unit {u} do not decode.")));
    }
    Ok((rollup, len))
}
/// The sums of leaf `c`, which are `off` behind the header of the pre-aggregates.
fn leaf_sums(seg: Segment<'_>, c: usize, off: u64) -> Result<&[u64], SiftError> {
    let slot = &seg.state().lagg.get()[c];
    if let Some(sums) = slot.get() {
        return Ok(sums);
    }
    let sums = seg.memory().alloc_zeroed_slice::<u64>(lagg_block_size(seg.nsb) / 8)?;
    seg.read(pagg_start(seg) + off, sums)?;
    let sums = &*sums;
    slot.set(Some(sums));
    Ok(sums)
}
/// The aggregates of leaf `col` over unit `u`.
pub(crate) fn unit_agg(seg: Segment<'_>, col: c_int, u: u32) -> Result<SiftCAggC, SiftError> {
    let h = seg_pagg_header_impl(seg)?;
    let z = leaf_zones(seg, col)?;
    let (c, nsb, idx) = (col as usize, seg.nsb as usize, u as usize);
    let store = seg.columns()[c].store;
    let mut agg = SiftCAggC {
        nvals: z.nvals[idx],
        nnull: z.nnull[idx],
        min: z.min[idx],
        max: z.max[idx],
        sum_f: if store == SIFT_COLS_F4 || store == SIFT_COLS_F8 { f64::from_bits(z.sum[idx] as u64) } else { 0.0 },
        zflags: z.flags[idx],
        ..Default::default()
    };
    let off = h.lagg_off(c);
    if off != 0 {
        let sums = leaf_sums(seg, c, off)?;
        agg.sum = SiftW128C { lo: sums[idx], hi: sums[nsb + idx] as i64 };
        agg.sumsq = SiftW128C { lo: sums[2 * nsb + idx], hi: sums[3 * nsb + idx] as i64 };
        agg.flags = u32_pair(sums[4 * nsb + idx / 2])[idx % 2];
        agg.has_sums = true;
    }
    Ok(agg)
}
/// The bytes of the rollups: of all key groups, and of the units as `sample` of them say.
pub(crate) fn rollup_bytes(seg: Segment<'_>, sample: u32) -> Result<f64, SiftError> {
    let nsb = seg.nsb;
    let n = nsb.min(sample);
    let mut bytes = 0.0f64;
    for k in 0..super_count(seg)? {
        bytes += super_blob(seg, k, SuperPart::Rollup)?.len() as f64;
    }
    for i in 0..n {
        let u = (u64::from(i) * u64::from(nsb) / u64::from(n)) as u32;
        let (rollup, len) = unit_rollup(seg, u, -1)?;
        if !rollup.is_null() {
            bytes += f64::from(len) * f64::from(nsb) / f64::from(n);
        }
    }
    Ok(bytes)
}
/// The cube that has dimension `dim` in unit `u`: of the rows, or of the elements of its list.
pub(crate) fn unit_dim_cube(seg: Segment<'_>, u: u32, dim: c_int) -> Result<(*const u8, u32), SiftError> {
    let list = seg.columns()[dim as usize].parent;
    if list < 0 { unit_cube(seg, u).map(|cube| cube.address()) } else { unit_rollup(seg, u, list.into()) }
}
/// The bytes of the part whose length is word `slot` behind the sums of the leaves, since `version`.
fn part_bytes(h: &PaggHeader<'_>, version: u32, slot: usize) -> u64 {
    if h.version < version { 0 } else { h.lagg_off(h.ncols as usize + slot) }
}
/// The bytes of the pre-aggregates of a segment.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct PaggBytes {
    pub sets: u64,
    pub runs: u64,
    pub sketches: u64,
    /// All other parts.
    pub rest: u64,
}
pub(crate) fn pagg_bytes(seg: Segment<'_>) -> Result<PaggBytes, SiftError> {
    let h = seg_pagg_header_impl(seg)?;
    let (sets, runs, sketches) = (part_bytes(&h, 3, 3), part_bytes(&h, 5, 7), part_bytes(&h, 7, 13));
    let all = seg.section(SIFT_SEC_DICTIDX).len - seg.state().pagg_end.get() as u64;
    Ok(PaggBytes { sets, runs, sketches, rest: all - sets - runs - sketches })
}
