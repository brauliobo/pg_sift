use crate::abi::bm::{
    SIFT_COL_FORMAT_KEYED, SIFT_COL_FORMAT_KEYGROUPS, SIFT_SEG_KEYED, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN,
    SUPER_KMAGIC, SUPER_MAGIC, SuperHeaderC,
};
use crate::common::align8_u64;
use crate::core::SIFT_PAGEMASK_WORDS;
pub use crate::maint::pick::SiftCSbSpanC;
use crate::pagg::types::SiftCSuperLeafC;
use crate::seg::blob::{Blob, BlobSection};
use crate::seg::pagg::{pagg_start, seg_pagg_header_impl};
use crate::seg::segment::Segment;
use crate::seg::{SiftColSegmentC, SuperUnits, seg_corrupt, u32_pair};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use core::mem::size_of;
use core::ops::Range;
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum SuperPart {
    Merged,
    Extra,
    Rollup,
}
#[inline]
pub(crate) fn super_leaf_ok(def: &SiftColDef) -> bool {
    def.store == SIFT_COLS_INT || def.store == SIFT_COLS_STR
}
#[inline]
fn super_x_merged(x: u64) -> u64 {
    x & u64::from(u32::MAX)
}
#[inline]
fn super_x_extra(x: u64) -> u64 {
    (x >> 32) & 0xFF_FFFF
}
#[inline]
pub(crate) fn super_x_sets(x: u64) -> u32 {
    ((x >> 56) & 0x7F) as u32
}
#[inline]
pub(crate) fn super_x_rollup(x: u64) -> bool {
    (x >> 63) != 0
}
#[inline]
pub(crate) fn super_pm_off(h: &SuperHeaderC) -> u64 {
    (size_of::<SuperHeaderC>() as u64) + if h.magic == SUPER_KMAGIC { u64::from(h.nsu) * 2 * 8 + 8 } else { 0 }
}
#[inline]
pub(crate) fn seg_keyed(seg: &SiftColSegmentC) -> bool {
    (seg.entry.flags & SIFT_SEG_KEYED) != 0 || seg.entry.format == SIFT_COL_FORMAT_KEYED
}
/// The superunit block, read on first use. None: the segment has none.
pub(crate) fn super_header(seg: Segment<'_>) -> Result<Option<&SuperUnits<'_>>, SiftError> {
    if let Some(units) = seg.state().super_units.get() {
        return Ok(units);
    }
    let ph = seg_pagg_header_impl(seg)?;
    let slot = ph.ncols as usize + 4;
    let units = if ph.version > 3 && ph.lagg_off(slot) != 0 {
        Some(read_super_units(seg, super_start(seg)?, ph.lagg_off(slot + 1))?)
    } else {
        None
    };
    seg.state().super_units.set(Some(units));
    Ok(units)
}
/// How far the superunit block is behind the header of the pre-aggregates.
fn super_off(seg: Segment<'_>) -> Result<u64, SiftError> {
    seg.state().read_pagg().map(|pagg| pagg.lagg_off(pagg.ncols as usize + 4))
}
/// Where the superunit block starts in the stream.
pub(crate) fn super_start(seg: Segment<'_>) -> Result<u64, SiftError> {
    Ok(pagg_start(seg) + super_off(seg)?)
}
fn read_super_units(seg: Segment<'_>, base: u64, bytes: u64) -> Result<&SuperUnits<'_>, SiftError> {
    let header: SuperHeaderC = seg.read_one(base)?;
    let hr = &header;
    let keyed = hr.magic == SUPER_KMAGIC;
    let nleaf = seg.columns().iter().filter(|d| super_leaf_ok(d)).count() as u32;
    let bad_hdr = (hr.magic != SUPER_MAGIC && !keyed)
        || hr.fan < SIFT_SUPER_MIN_FAN
        || hr.fan > (SIFT_SUPER_MAX_FAN as u32)
        || if keyed {
            seg.entry.format < SIFT_COL_FORMAT_KEYGROUPS || hr.nsu == 0 || hr.nsu > seg.nsb
        } else {
            hr.nsu != seg.nsb.div_ceil(hr.fan) || (hr.nsu == 1 && hr.fan != seg.nsb)
        }
        || hr.nleaf != nleaf;
    if bad_hdr {
        return Err(seg_corrupt(format!(
            "The superunit block starts with 0x{:08x}, groups of {} units, {} groups and {} leaves for {} units and {nleaf} leaves.",
            hr.magic, hr.fan, hr.nsu, hr.nleaf, seg.nsb
        )));
    }
    let need = super_pm_off(hr)
        + u64::from(seg.nsb) * (SIFT_PAGEMASK_WORDS as u64) * 8
        + u64::from(nleaf) * u64::from(hr.nsu) * (size_of::<SiftCSuperLeafC>() as u64);
    let bad_cube = if hr.cubedir_off == 0 {
        hr.cube_bytes != 0 || bytes < need
    } else {
        hr.cubedir_off != need || hr.cube_bytes > bytes || bytes < need + u64::from(hr.nsu + 1) * 8 + hr.cube_bytes
    };
    if bad_cube {
        return Err(seg_corrupt(format!(
            "The superunit block holds {bytes} bytes, its sections say {need} and a cube of {} bytes at {}.",
            hr.cube_bytes, hr.cubedir_off
        )));
    }
    let setsat = need + if hr.cubedir_off != 0 { u64::from(hr.nsu + 1) * 8 + hr.cube_bytes } else { 0 };
    let mut anysets = false;
    let memory = seg.memory();
    let (mut group_units, mut cubes): (&[u32], &[u64]) = (&[], &[]);
    let nsu = hr.nsu as usize;
    if keyed {
        let words = memory.alloc_slice(&vec![0u64; 2 * nsu + 1])?;
        seg.read(base + size_of::<SuperHeaderC>() as u64, words)?;
        let rep_fan = words[nsu];
        if rep_fan != u64::from(hr.fan) {
            return Err(seg_corrupt(format!(
                "The superunit block asks for groups of {} units and repeats {rep_fan}.",
                hr.fan
            )));
        }
        let pairs: Vec<u32> = words[..nsu].iter().flat_map(|&word| u32_pair(word)).collect();
        (group_units, cubes) = (memory.alloc_slice(&pairs)?, &words[nsu + 1..]);
        let (firsts, counts) = group_units.split_at(nsu);
        let mut end = 0u32;
        for k in 0..nsu {
            let (first, n, xk) = (firsts[k], counts[k], cubes[k]);
            if !super_x_rollup(xk) && super_x_extra(xk) != 0 {
                return Err(seg_corrupt(format!(
                    "The key group {k} of the superunit block has no rollup of the rows and the bytes of one."
                )));
            }
            anysets |= super_x_sets(xk) != 0;
            let (prev_f, prev_n) = if k > 0 { (firsts[k - 1], counts[k - 1]) } else { (0, 0) };
            if n < SIFT_SUPER_MIN_FAN
                || n > (SIFT_SUPER_MAX_FAN as u32)
                || u64::from(first) + u64::from(n) > u64::from(seg.nsb)
                || (k > 0 && (first < prev_f || (first == prev_f && n >= prev_n)))
                || (k > 0 && first < end && first + n > end)
            {
                return Err(seg_corrupt(format!(
                    "The key group {k} of the superunit block holds {n} units from unit {first} of {} (the previous group is {prev_n} units from unit {prev_f}).",
                    seg.nsb
                )));
            }
            if k == 0 || first >= end {
                end = first + n;
            }
        }
    }
    let sets_bad = if anysets { bytes <= setsat + u64::from(hr.nsu + 1) * 8 } else { bytes != setsat };
    if sets_bad {
        let msg_tail = if anysets { "its groups have" } else { "no group has" };
        return Err(seg_corrupt(format!(
            "The superunit block holds {bytes} bytes, its cubes end at {setsat} and {msg_tail} id sets."
        )));
    }
    let (first, units) = group_units.split_at(group_units.len() / 2);
    let sets_bytes = if anysets { bytes - setsat - u64::from(hr.nsu + 1) * 8 } else { 0 };
    let units = SuperUnits { header, first, units, cubes, sets_at: setsat, sets_bytes };
    Ok(memory.alloc(units)?)
}
/// The units of a group, 0 when the segment has no superunits.
pub(crate) fn super_fan(seg: Segment<'_>) -> Result<u32, SiftError> {
    Ok(super_header(seg)?.map_or(0, |units| units.header.fan))
}
/// The number of groups in the superunit block.
pub(crate) fn super_count(seg: Segment<'_>) -> Result<u32, SiftError> {
    Ok(super_header(seg)?.map_or(0, |units| units.header.nsu))
}
/// A part of the cube of group `k`, empty when there is none.
pub(crate) fn super_blob(seg: Segment<'_>, k: u32, part: SuperPart) -> Result<Blob<'_>, SiftError> {
    let kept = &seg.state().super_cube;
    let Some(units) = super_header(seg)?.filter(|units| units.header.cubedir_off != 0 && k < units.header.nsu) else {
        return Ok(Blob::empty(&kept.room));
    };
    let hr = &units.header;
    let (x, xe) = if hr.magic == SUPER_KMAGIC {
        let xk = units.cubes[k as usize];
        let xm = super_x_merged(xk);
        let xe = if super_x_rollup(xk) { super_x_extra(xk) } else { u64::MAX - xm };
        if part == SuperPart::Rollup && !super_x_rollup(xk) {
            return Ok(Blob::empty(&kept.room));
        }
        (xm, xe)
    } else {
        if part != SuperPart::Merged {
            return Ok(Blob::empty(&kept.room));
        }
        (u64::MAX, 0)
    };
    let (from, to) = match part {
        SuperPart::Merged => (0, x),
        SuperPart::Extra => (x, x + xe),
        SuperPart::Rollup => (x + xe, u64::MAX),
    };
    let section = BlobSection { count: hr.nsu, dir_off: super_off(seg)? + hr.cubedir_off, bytes: hr.cube_bytes };
    section.read(seg, k, from..to, &kept.starts, &kept.room)
}
/// What the block says about the cube and the id sets of key group `k`.
fn group_word(seg: Segment<'_>, k: u32) -> Result<Option<u64>, SiftError> {
    Ok(super_header(seg)?.and_then(|units| units.cubes.get(k as usize)).copied())
}
/// The kinds of id sets of key group `k`.
pub(crate) fn group_set_kinds(seg: Segment<'_>, k: u32) -> Result<u32, SiftError> {
    Ok(group_word(seg, k)?.map_or(0, super_x_sets))
}
pub(crate) fn group_has_rollup(seg: Segment<'_>, k: u32) -> Result<bool, SiftError> {
    Ok(group_word(seg, k)?.is_some_and(super_x_rollup))
}
/// The key groups that `counts` accepts by their word, and their units.
fn count_groups(seg: Segment<'_>, counts: fn(u64) -> bool) -> Result<(u32, u32), SiftError> {
    let groups = super_header(seg)?.into_iter().flat_map(|units| units.units.iter().zip(units.cubes));
    Ok(groups.filter(|&(_, &x)| counts(x)).fold((0, 0), |(groups, units), (&n, _)| (groups + 1, units + n)))
}
/// The key groups with id sets, and their units.
pub(crate) fn groups_with_sets(seg: Segment<'_>) -> Result<(u32, u32), SiftError> {
    count_groups(seg, |x| super_x_sets(x) != 0)
}
/// The key groups with a rollup, and their units.
pub(crate) fn groups_with_rollup(seg: Segment<'_>) -> Result<(u32, u32), SiftError> {
    count_groups(seg, super_x_rollup)
}
/// The id sets of a key group.
#[derive(Debug)]
pub(crate) struct GroupSets<'s> {
    blob: Blob<'s>,
    days: Range<usize>,
    sets: usize,
}
impl GroupSets<'_> {
    /// The cells of days.
    pub(crate) fn days(&self) -> &[u8] {
        &self.blob[self.days.clone()]
    }
    /// The sets that follow them.
    pub(crate) fn sets(&self) -> &[u8] {
        &self.blob[self.sets..]
    }
}
/// The id sets of key group `k`. None: it has none.
pub(crate) fn group_sets(seg: Segment<'_>, k: u32) -> Result<Option<GroupSets<'_>>, SiftError> {
    let kept = &seg.state().group_sets;
    if let Some(blob) = Blob::kept(&kept.room, k) {
        return split_group_sets(blob, k).map(Some);
    }
    let Some(units) =
        super_header(seg)?.filter(|units| units.cubes.get(k as usize).is_some_and(|&x| super_x_sets(x) != 0))
    else {
        return Ok(None);
    };
    let (count, bytes) = (units.header.nsu, units.sets_bytes);
    let section = BlobSection { count, dir_off: super_off(seg)? + units.sets_at, bytes };
    let mut blob = section.blob(seg, k, kept)?;
    if blob.is_empty() {
        return Ok(None);
    }
    let starts = kept.starts.get().unwrap_or_default();
    let (first, end) = (starts[0], starts[count as usize]);
    if first != 0 || end != bytes {
        return Err(seg_corrupt(format!("The id sets of the key groups end at {end} of {bytes} bytes.")));
    }
    blob.keep_as(k);
    split_group_sets(blob, k).map(Some)
}
fn split_group_sets(blob: Blob<'_>, k: u32) -> Result<GroupSets<'_>, SiftError> {
    let len = blob.len();
    let Some((days, rest)) = blob.split_first_chunk::<8>() else {
        return Err(seg_corrupt(format!("The id sets of key group {k} start with truncated header in {len}.")));
    };
    let days = u64::from_ne_bytes(*days);
    if days > rest.len() as u64 || align8_u64(days) > rest.len() as u64 {
        return Err(seg_corrupt(format!(
            "The id sets of key group {k} start with {days} bytes of cells of days, in {len}."
        )));
    }
    let (days, sets) = (8..8 + days as usize, 8 + align8_u64(days) as usize);
    if blob[days.end..sets].iter().any(|&byte| byte != 0) {
        return Err(seg_corrupt(format!(
            "The cells of days of key group {k} are followed by a byte that is not padding."
        )));
    }
    Ok(GroupSets { blob, days, sets })
}
/// The page mask of one unit.
pub(crate) type PageMask = [u64; SIFT_PAGEMASK_WORDS];
/// Reads the page masks of units from unit `first` on.
pub(crate) fn read_page_masks(seg: Segment<'_>, first: u32, masks: &mut [PageMask]) -> Result<(), SiftError> {
    let n = masks.len();
    let in_segment = n <= SIFT_SUPER_MAX_FAN && u64::from(first) + n as u64 <= u64::from(seg.nsb);
    let Some(units) = super_header(seg)?.filter(|_| in_segment) else {
        return Err(seg_corrupt(format!("The page masks of {n} units from unit {first} were asked for.")));
    };
    let at = super_pm_off(&units.header) + u64::from(first) * size_of::<PageMask>() as u64;
    seg.read(super_start(seg)? + at, masks)
}
/// The page mask of unit `u`. None: the segment has none.
pub(crate) fn page_mask(seg: Segment<'_>, u: u32) -> Result<Option<PageMask>, SiftError> {
    if super_header(seg)?.is_none() || u >= seg.nsb {
        return Ok(None);
    }
    let mut mask = [[0; SIFT_PAGEMASK_WORDS]];
    read_page_masks(seg, u, &mut mask)?;
    Ok(Some(mask[0]))
}
/// The group that starts at unit `u`, after `skip` others that do.
pub(crate) fn super_at(seg: Segment<'_>, u: u32, skip: u32) -> Result<Option<u32>, SiftError> {
    let Some(units) = super_header(seg)?.filter(|_| u < seg.nsb) else {
        return Ok(None);
    };
    let hr = &units.header;
    if hr.magic == SUPER_MAGIC {
        return Ok((skip == 0 && u.is_multiple_of(hr.fan)).then_some(u / hr.fan));
    }
    let k = units.first.partition_point(|&v| v < u) as u32 + skip;
    Ok((units.first.get(k as usize) == Some(&u)).then_some(k))
}
/// The first unit of group `k` and the number of its units.
pub(crate) fn super_range(seg: Segment<'_>, k: u32) -> Result<(u32, u32), SiftError> {
    let Some(units) = super_header(seg)? else {
        return Err(seg_corrupt(format!("The units of superunit {k} were asked for, the segment has none.")));
    };
    let hr = &units.header;
    if hr.magic == SUPER_MAGIC {
        let first = k * hr.fan;
        return Ok((first, hr.fan.min(seg.nsb - first)));
    }
    Ok((units.first[k as usize], units.units[k as usize]))
}
/// The group of the `n` units from unit `first` on.
pub(crate) fn super_of(seg: Segment<'_>, first: u32, n: u32) -> Result<Option<u32>, SiftError> {
    let mut skip = 0;
    while let Some(k) = super_at(seg, first, skip)? {
        if super_range(seg, k)?.1 == n {
            return Ok(Some(k));
        }
        skip += 1;
    }
    Ok(None)
}
