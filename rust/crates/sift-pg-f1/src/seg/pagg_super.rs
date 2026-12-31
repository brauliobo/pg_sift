use crate::abi::bm::{
    SIFT_COL_FORMAT_KEYED, SIFT_COL_FORMAT_KEYGROUPS, SIFT_SEC_DICTIDX, SIFT_SEG_KEYED, SIFT_SUPER_MAX_FAN,
    SIFT_SUPER_MIN_FAN, SUPER_KMAGIC, SUPER_MAGIC, SuperHeaderC,
};
use crate::common::align8_u64;
use crate::core::SIFT_PAGEMASK_WORDS;
pub use crate::maint::pick::SiftCSbSpanC;
use crate::pagg::types::SiftCSuperLeafC;
use crate::seg::core::seg_read_impl;
use crate::seg::pagg::{BlobSection, read_kept_blob, seg_pagg_header_impl};
use crate::seg::sets::seg_read_struct;
use crate::seg::{SiftColSegmentC, SuperUnits, seg_corrupt, seg_sec_ref, u32_pair};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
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
///
/// # Safety
/// `seg` is an open segment, which outlives the block, and nothing borrows its private state.
pub(crate) unsafe fn super_header(
    seg: *mut SiftColSegmentC,
) -> Result<Option<&'static SuperUnits<'static>>, SiftError> {
    unsafe {
        if let Some(units) = (*(*seg).private()).super_units {
            return Ok(units);
        }
        let ph = seg_pagg_header_impl(seg)?;
        let slot = ph.ncols as usize + 4;
        let units = if ph.version > 3 && ph.lagg_off(slot) != 0 {
            Some(read_super_units(seg, ph.lagg_off(slot), ph.lagg_off(slot + 1), ph.ncols as usize)?)
        } else {
            None
        };
        (*(*seg).private()).super_units = Some(units);
        Ok(units)
    }
}
unsafe fn read_super_units(
    seg: *mut SiftColSegmentC,
    sdir_off: u64,
    bytes: u64,
    ncols: usize,
) -> Result<&'static SuperUnits<'static>, SiftError> {
    unsafe {
        let s = &*seg;
        let base = seg_sec_ref(s, SIFT_SEC_DICTIDX).off + (*s.private()).pagg_end as u64 + sdir_off;
        let header: SuperHeaderC = seg_read_struct(seg, base)?;
        let hr = &header;
        let keyed = hr.magic == SUPER_KMAGIC;
        let nleaf = (&*s.schema).cols()[..ncols].iter().filter(|d| super_leaf_ok(d)).count() as u32;
        let bad_hdr = (hr.magic != SUPER_MAGIC && !keyed)
            || hr.fan < SIFT_SUPER_MIN_FAN
            || hr.fan > (SIFT_SUPER_MAX_FAN as u32)
            || if keyed {
                s.entry.format < SIFT_COL_FORMAT_KEYGROUPS || hr.nsu == 0 || hr.nsu > s.nsb
            } else {
                hr.nsu != s.nsb.div_ceil(hr.fan) || (hr.nsu == 1 && hr.fan != s.nsb)
            }
            || hr.nleaf != nleaf;
        if bad_hdr {
            return Err(seg_corrupt(format!(
                "The superunit block starts with 0x{:08x}, groups of {} units, {} groups and {} leaves for {} units and {nleaf} leaves.",
                hr.magic, hr.fan, hr.nsu, hr.nleaf, s.nsb
            )));
        }
        let need = super_pm_off(hr)
            + u64::from(s.nsb) * (SIFT_PAGEMASK_WORDS as u64) * 8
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
        let memory = McxtRef::from_raw(s.mcxt);
        let (mut group_units, mut cubes): (&[u32], &[u64]) = (&[], &[]);
        let nsu = hr.nsu as usize;
        if keyed {
            let words = memory.alloc_slice(&vec![0u64; 2 * nsu + 1])?;
            let at = base + size_of::<SuperHeaderC>() as u64;
            seg_read_impl(seg, at, size_of_val(words), words.as_mut_ptr().cast())?;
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
                    || u64::from(first) + u64::from(n) > u64::from(s.nsb)
                    || (k > 0 && (first < prev_f || (first == prev_f && n >= prev_n)))
                    || (k > 0 && first < end && first + n > end)
                {
                    return Err(seg_corrupt(format!(
                        "The key group {k} of the superunit block holds {n} units from unit {first} of {} (the previous group is {prev_n} units from unit {prev_f}).",
                        s.nsb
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
        let kept: &'static [SuperUnits<'static>] = memory.alloc_slice(&[units])?;
        Ok(&kept[0])
    }
}
pub(crate) unsafe fn cseg_super_count_impl(seg: *mut SiftColSegmentC) -> Result<u32, SiftError> {
    unsafe { Ok(super_header(seg)?.map_or(0, |units| units.header.nsu)) }
}
pub(crate) unsafe fn super_blob(
    seg: *mut SiftColSegmentC,
    k: u32,
    part: SuperPart,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    unsafe {
        *len_out = 0;
        let Some(units) = super_header(seg)? else {
            return Ok(ptr::null());
        };
        let hr = &units.header;
        let pv = &*(&*seg).private();
        if hr.cubedir_off == 0 || k >= hr.nsu {
            return Ok(ptr::null());
        }
        let (x, xe) = if hr.magic == SUPER_KMAGIC {
            let xk = units.cubes[k as usize];
            let xm = super_x_merged(xk);
            let xe = if super_x_rollup(xk) { super_x_extra(xk) } else { u64::MAX - xm };
            if part == SuperPart::Rollup && !super_x_rollup(xk) {
                return Ok(ptr::null());
            }
            (xm, xe)
        } else {
            if part != SuperPart::Merged {
                return Ok(ptr::null());
            }
            (u64::MAX, 0)
        };
        let (from, to) = match part {
            SuperPart::Merged => (0, x),
            SuperPart::Extra => (x, x + xe),
            SuperPart::Rollup => (x + xe, u64::MAX),
        };
        let pagg_r = pv.read_pagg()?;
        let sdir = pagg_r.lagg_off((pagg_r.ncols as usize) + 4);
        let section = BlobSection { count: hr.nsu, dir_off: sdir + hr.cubedir_off, bytes: hr.cube_bytes };
        read_kept_blob(seg, section, k, from..to, |pv| &mut pv.super_cube, len_out)
    }
}
pub(crate) unsafe fn cseg_super_rollup_impl(
    seg: *mut SiftColSegmentC,
    k: u32,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    unsafe { super_blob(seg, k, SuperPart::Rollup, len_out) }
}
/// The kinds of id sets of key group `k`.
///
/// # Safety
/// `seg` is an open segment and nothing borrows its private state.
pub(crate) unsafe fn super_dset_mask_impl(seg: *mut SiftColSegmentC, k: u32) -> Result<u32, SiftError> {
    let units = unsafe { super_header(seg) }?;
    Ok(units.and_then(|units| units.cubes.get(k as usize)).map_or(0, |&x| super_x_sets(x)))
}
/// # Safety
/// `seg` is an open segment and nothing borrows its private state.
pub(crate) unsafe fn super_has_rollup_impl(seg: *mut SiftColSegmentC, k: u32) -> Result<bool, SiftError> {
    let units = unsafe { super_header(seg) }?;
    Ok(units.and_then(|units| units.cubes.get(k as usize)).is_some_and(|&x| super_x_rollup(x)))
}
/// The id sets of key group `k`: the cells of days, then the rest. None: it has none.
///
/// # Safety
/// `seg` is an open segment, nothing borrows its private state, and the bytes are not used after the sets of another
/// group are read.
pub(crate) unsafe fn super_sets_part<'s>(
    seg: *mut SiftColSegmentC,
    k: u32,
) -> Result<Option<(&'s [u8], &'s [u8])>, SiftError> {
    unsafe {
        let pv = &mut *(*seg).private();
        if let Some((at, len)) = pv.sets_kept
            && at == k
        {
            return split_group_sets(pv.group_sets.room.kept(len), k).map(Some);
        }
        let Some(units) =
            super_header(seg)?.filter(|units| units.cubes.get(k as usize).is_some_and(|&x| super_x_sets(x) != 0))
        else {
            return Ok(None);
        };
        let pv = &mut *(*seg).private();
        pv.sets_kept = None;
        let pagg = pv.read_pagg()?;
        let sdir = pagg.lagg_off((pagg.ncols as usize) + 4);
        let (count, bytes) = (units.header.nsu, units.sets_bytes);
        let section = BlobSection { count, dir_off: sdir + units.sets_at, bytes };
        let mut len = 0u32;
        if read_kept_blob(seg, section, k, 0..u64::MAX, |pv| &mut pv.group_sets, &mut len)?.is_null() {
            return Ok(None);
        }
        let pv = &mut *(*seg).private();
        let starts = pv.group_sets.starts.unwrap_or_default();
        let (first, end) = (starts[0], starts[count as usize]);
        if first != 0 || end != bytes {
            return Err(seg_corrupt(format!("The id sets of the key groups end at {end} of {bytes} bytes.")));
        }
        let parts = split_group_sets(pv.group_sets.room.kept(len as usize), k)?;
        pv.sets_kept = Some((k, len as usize));
        Ok(Some(parts))
    }
}
fn split_group_sets(blob: &[u8], k: u32) -> Result<(&[u8], &[u8]), SiftError> {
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
    let (padded, sets) = rest.split_at(align8_u64(days) as usize);
    let (days, padding) = padded.split_at(days as usize);
    if padding.iter().any(|&byte| byte != 0) {
        return Err(seg_corrupt(format!(
            "The cells of days of key group {k} are followed by a byte that is not padding."
        )));
    }
    Ok((days, sets))
}
pub(crate) unsafe fn unit_pagemasks_impl(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    pm: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        let in_segment = n <= SIFT_SUPER_MAX_FAN as u32 && u64::from(first) + u64::from(n) <= u64::from(s.nsb);
        let Some(units) = super_header(seg)?.filter(|_| in_segment) else {
            return Err(seg_corrupt(format!("The page masks of {n} units from unit {first} were asked for.")));
        };
        let (hr, pv) = (&units.header, &*s.private());
        let pagg_r = pv.read_pagg()?;
        let sdir = pagg_r.lagg_off((pagg_r.ncols as usize) + 4);
        let off = seg_sec_ref(s, SIFT_SEC_DICTIDX).off
            + (pv.pagg_end as u64)
            + sdir
            + super_pm_off(hr)
            + u64::from(first) * (SIFT_PAGEMASK_WORDS as u64) * 8;
        seg_read_impl(seg, off, (n as usize) * SIFT_PAGEMASK_WORDS * 8, pm.cast())
    }
}
pub(crate) unsafe fn super_at_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    skip: u32,
    k_out: &mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        let s = &*seg;
        let Some(units) = super_header(seg)? else {
            return Ok(false);
        };
        let hr = &units.header;
        if u >= s.nsb {
            return Ok(false);
        }
        if hr.magic == SUPER_MAGIC {
            *k_out = u / hr.fan;
            return Ok(skip == 0 && u.is_multiple_of(hr.fan));
        }
        let lo = units.first.partition_point(|&v| v < u) as u32;
        let k = lo + skip;
        *k_out = k;
        Ok(units.first.get(k as usize) == Some(&u))
    }
}
pub(crate) unsafe fn super_range_impl(
    seg: *mut SiftColSegmentC,
    k: u32,
    first: &mut u32,
    n: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        let Some(units) = super_header(seg)? else {
            return Err(seg_corrupt(format!("The units of superunit {k} were asked for, the segment has none.")));
        };
        let hr = &units.header;
        if hr.magic == SUPER_MAGIC {
            let f = k * hr.fan;
            *first = f;
            *n = hr.fan.min(s.nsb - f);
        } else {
            *first = units.first[k as usize];
            *n = units.units[k as usize];
        }
        Ok(())
    }
}
