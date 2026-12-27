//! Format 1 segment superunits, key groups, page masks, and superblock spans
//! (`seg/pagg.c` part 2 cutover).

use crate::seg::seg_core::seg_read_impl;
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::abi::bm::{
    SIFT_COL_FORMAT_KEYED, SIFT_COL_FORMAT_KEYGROUPS, SIFT_SEC_DICTIDX, SIFT_SEG_KEYED,
    SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, SUPER_KMAGIC, SUPER_MAGIC, SuperHeaderC,
};
use crate::common::align8_u64;
use crate::core::SIFT_PAGEMASK_WORDS;
use crate::pagg::types::SiftCSuperLeafC;
use crate::seg::pagg::{seg_pagg_header_impl, seg_unit_blob_part};
use crate::seg::{SiftColSegmentC, seg_corrupt, seg_sec_ref};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use crate::table::host_helpers::{host_alloc, host_free};

pub use crate::maint::pick::SiftCSbSpanC;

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
fn super_x_sets(x: u64) -> u32 {
    ((x >> 56) & 0x7F) as u32
}

#[inline]
fn super_x_rollup(x: u64) -> bool {
    (x >> 63) != 0
}

#[inline]
pub(crate) fn super_pm_off(h: &SuperHeaderC) -> u64 {
    (size_of::<SuperHeaderC>() as u64)
        + if h.magic == SUPER_KMAGIC {
            u64::from(h.nsu) * 2 * 8 + 8
        } else {
            0
        }
}

#[inline]
pub(crate) fn seg_keyed(seg: &SiftColSegmentC) -> bool {
    (seg.entry.flags & SIFT_SEG_KEYED) != 0 || seg.entry.format == SIFT_COL_FORMAT_KEYED
}

pub(crate) unsafe fn super_header(
    seg: *mut SiftColSegmentC,
) -> Result<*const SuperHeaderC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let pv = &mut *s.priv_ptr;
        if pv.super_checked {
            return Ok(pv.super_hdr);
        }
        let ph = &*seg_pagg_header_impl(seg)?;
        let ncols = ph.ncols as usize;
        let sdir_off = if ph.version > 3 {
            ph.lagg_off(ncols + 4)
        } else {
            0
        };
        if sdir_off != 0 {
            let bytes = ph.lagg_off(ncols + 5);
            let base = seg_sec_ref(s, SIFT_SEC_DICTIDX).off + (pv.pagg_end as u64) + sdir_off;
            let h: *mut SuperHeaderC =
                host_alloc(s.mcxt, size_of::<SuperHeaderC>(), 8, false).cast();
            seg_read_impl(seg, base, size_of::<SuperHeaderC>(), h.cast())?;
            let hr = &*h;
            let keyed = hr.magic == SUPER_KMAGIC;
            let mut nleaf = 0u32;
            for c in 0..ncols {
                if super_leaf_ok(&*(*s.schema).cols.add(c)) {
                    nleaf += 1;
                }
            }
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
                hr.cubedir_off != need
                    || hr.cube_bytes > bytes
                    || bytes < need + u64::from(hr.nsu + 1) * 8 + hr.cube_bytes
            };
            if bad_cube {
                return Err(seg_corrupt(format!(
                    "The superunit block holds {bytes} bytes, its sections say {need} and a cube of {} bytes at {}.",
                    hr.cube_bytes, hr.cubedir_off
                )));
            }
            let setsat = need
                + if hr.cubedir_off != 0 {
                    u64::from(hr.nsu + 1) * 8 + hr.cube_bytes
                } else {
                    0
                };
            let mut anysets = false;
            if keyed {
                let nsu = hr.nsu as usize;
                let bytes_g = nsu * 2 * size_of::<u32>();
                let total_raw = bytes_g + 8 + nsu * 8;
                let raw: *mut u8 = host_alloc(s.mcxt, total_raw, 8, false).cast();

                seg_read_impl(
                    seg,
                    base + (size_of::<SuperHeaderC>() as u64),
                    total_raw,
                    raw,
                )?;
                let rep_fan = *raw.add(bytes_g).cast::<u64>();
                if rep_fan != u64::from(hr.fan) {
                    return Err(seg_corrupt(format!(
                        "The superunit block asks for groups of {} units and repeats {rep_fan}.",
                        hr.fan
                    )));
                }
                let g = raw.cast::<u32>();
                let xs = raw.add(bytes_g + 8).cast::<u64>();
                let mut end = 0u32;
                for k in 0..nsu {
                    let (first, n, xk) = (*g.add(k), *g.add(nsu + k), *xs.add(k));
                    if !super_x_rollup(xk) && super_x_extra(xk) != 0 {
                        return Err(seg_corrupt(format!(
                            "The key group {k} of the superunit block has no rollup of the rows and the bytes of one."
                        )));
                    }
                    anysets |= super_x_sets(xk) != 0;
                    let (prev_f, prev_n) = if k > 0 {
                        (*g.add(k - 1), *g.add(nsu + k - 1))
                    } else {
                        (0, 0)
                    };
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
                pv.sgfirst = g;
                pv.sgn = g.add(nsu);
                pv.sgx = xs;
            }
            let sets_bad = if anysets {
                bytes <= setsat + u64::from(hr.nsu + 1) * 8
            } else {
                bytes != setsat
            };
            if sets_bad {
                let msg_tail = if anysets {
                    "its groups have"
                } else {
                    "no group has"
                };
                return Err(seg_corrupt(format!(
                    "The superunit block holds {bytes} bytes, its cubes end at {setsat} and {msg_tail} id sets."
                )));
            }
            pv.setsat = setsat;
            pv.setsbytes = if anysets {
                bytes - setsat - u64::from(hr.nsu + 1) * 8
            } else {
                0
            };
            pv.super_hdr = h;
            pv.sleaf = host_alloc(
                s.mcxt,
                ncols.max(1) * size_of::<*mut SiftCSuperLeafC>(),
                8,
                true,
            )
            .cast();
        }
        pv.super_checked = true;
        Ok(pv.super_hdr)
    }
}

pub(crate) unsafe fn cseg_super_count_impl(seg: *mut SiftColSegmentC) -> Result<u32, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = super_header(seg)?;
        Ok(if h.is_null() { 0 } else { (*h).nsu })
    }
}

pub(crate) unsafe fn super_blob(
    seg: *mut SiftColSegmentC,
    k: u32,
    part: SuperPart,
    len_out: *mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *len_out = 0;
        let h = super_header(seg)?;
        if h.is_null() {
            return Ok(ptr::null());
        }
        let (hr, pv) = (&*h, &mut *(*seg).priv_ptr);
        if hr.cubedir_off == 0 || k >= hr.nsu {
            return Ok(ptr::null());
        }
        let (x, xe) = if hr.magic == SUPER_KMAGIC {
            let xk = *pv.sgx.add(k as usize);
            let xm = super_x_merged(xk);
            let xe = if super_x_rollup(xk) {
                super_x_extra(xk)
            } else {
                u64::MAX - xm
            };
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
        let sdir = (*pv.pagg).lagg_off(((*pv.pagg).ncols as usize) + 4);

        seg_unit_blob_part(
            seg,
            hr.nsu,
            k,
            sdir + hr.cubedir_off,
            hr.cube_bytes,
            &mut pv.supdir,
            &mut pv.supbuf,
            &mut pv.supcap,
            from,
            to,
            len_out,
        )
    }
}

pub(crate) unsafe fn cseg_super_rollup_impl(
    seg: *mut SiftColSegmentC,
    k: u32,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: `seg` and `len_out` are valid.
    unsafe { super_blob(seg, k, SuperPart::Rollup, len_out) }
}

pub(crate) unsafe fn super_dset_mask_impl(
    seg: *mut SiftColSegmentC,
    k: u32,
) -> Result<u32, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = super_header(seg)?;
        if h.is_null() {
            return Ok(0);
        }
        let hr = &*h;
        if hr.magic == SUPER_KMAGIC && k < hr.nsu {
            Ok(super_x_sets(*(*(*seg).priv_ptr).sgx.add(k as usize)))
        } else {
            Ok(0)
        }
    }
}

pub(crate) unsafe fn super_has_rollup_impl(
    seg: *mut SiftColSegmentC,
    k: u32,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = super_header(seg)?;
        if h.is_null() {
            return Ok(false);
        }
        let hr = &*h;
        if hr.magic == SUPER_KMAGIC && k < hr.nsu {
            Ok(super_x_rollup(*(*(*seg).priv_ptr).sgx.add(k as usize)))
        } else {
            Ok(false)
        }
    }
}

pub(crate) unsafe fn super_sets_part(
    seg: *mut SiftColSegmentC,
    k: u32,
    len_out: *mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pv = &mut *(*seg).priv_ptr;
        if pv.setsblob.is_null() || pv.setsk != k {
            if super_dset_mask_impl(seg, k)? == 0 {
                *len_out = 0;
                return Ok(ptr::null());
            }
            let (nsu, sdir) = (
                (*pv.super_hdr).nsu,
                (*pv.pagg).lagg_off(((*pv.pagg).ncols as usize) + 4),
            );
            let b = seg_unit_blob_part(
                seg,
                nsu,
                k,
                sdir + pv.setsat,
                pv.setsbytes,
                &mut pv.setsdir,
                &mut pv.setsbuf,
                &mut pv.setscap,
                0,
                u64::MAX,
                len_out,
            )?;
            if b.is_null() {
                return Ok(ptr::null());
            }
            let (d0, dn) = (*pv.setsdir, *pv.setsdir.add(nsu as usize));
            if d0 != 0 || dn != pv.setsbytes {
                return Err(seg_corrupt(format!(
                    "The id sets of the key groups end at {dn} of {} bytes.",
                    pv.setsbytes
                )));
            }
            let blen = *len_out;
            if blen < 8 {
                return Err(seg_corrupt(format!(
                    "The id sets of key group {k} start with truncated header in {blen}."
                )));
            }
            let days = ptr::read_unaligned(b.cast::<u64>());
            let days_aligned = align8_u64(days);
            if days_aligned > u64::from(blen - 8) {
                return Err(seg_corrupt(format!(
                    "The id sets of key group {k} start with {days} bytes of cells of days, in {blen}."
                )));
            }
            for i in days..days_aligned {
                if *b.add(8 + (i as usize)) != 0 {
                    return Err(seg_corrupt(format!(
                        "The cells of days of key group {k} are followed by a byte that is not padding."
                    )));
                }
            }

            if !pv.setsblob.is_null() {
                host_free(pv.setsblob);
            }
            pv.setsblob = host_alloc((*seg).mcxt, blen as usize, 8, false).cast();
            ptr::copy_nonoverlapping(b, pv.setsblob, blen as usize);

            pv.setslen = blen;
            pv.setsk = k;
        }
        *len_out = pv.setslen;
        Ok(pv.setsblob)
    }
}

pub(crate) unsafe fn unit_pagemasks_impl(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    pm: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = super_header(seg)?;
        let s = &*seg;
        if h.is_null()
            || n > (SIFT_SUPER_MAX_FAN as u32)
            || u64::from(first) + u64::from(n) > u64::from(s.nsb)
        {
            return Err(seg_corrupt(format!(
                "The page masks of {n} units from unit {first} were asked for."
            )));
        }
        let (hr, pv) = (&*h, &*s.priv_ptr);
        let sdir = (*pv.pagg).lagg_off(((*pv.pagg).ncols as usize) + 4);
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
    k_out: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = super_header(seg)?;
        if h.is_null() || u >= (*seg).nsb {
            return Ok(false);
        }
        let hr = &*h;
        if hr.magic == SUPER_MAGIC {
            *k_out = u / hr.fan;
            return Ok(skip == 0 && u.is_multiple_of(hr.fan));
        }
        let sgfirst = core::slice::from_raw_parts((*(*seg).priv_ptr).sgfirst, hr.nsu as usize);
        let lo = sgfirst.partition_point(|&v| v < u) as u32;
        let k = lo + skip;
        *k_out = k;
        Ok(k < hr.nsu && sgfirst[k as usize] == u)
    }
}

pub(crate) unsafe fn super_range_impl(
    seg: *mut SiftColSegmentC,
    k: u32,
    first: *mut u32,
    n: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let hr = &*super_header(seg)?;
        let s = &*seg;
        let pv = &*s.priv_ptr;
        if hr.magic == SUPER_MAGIC {
            let f = k * hr.fan;

            *first = f;
            *n = hr.fan.min(s.nsb - f);
        } else {
            *first = *pv.sgfirst.add(k as usize);
            *n = *pv.sgn.add(k as usize);
        }
        Ok(())
    }
}
