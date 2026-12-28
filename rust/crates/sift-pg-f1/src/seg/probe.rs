use crate::abi::bm::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_DIRTY, SIFT_SEG_KEYED};
use crate::common::host_out;
use crate::seg::dead::{cseg_dead_fits_impl, cseg_unit_dead_impl};
use crate::seg::{GOrdLeafC, SIFT_SB_SHIFT, SiftColSegmentC, seg_corrupt, sift_r3_cseg_unit_of_sb};
use crate::table::col::api::{SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4};
use crate::table::col::gorder::meta::sift_cgord_leaf_ok;
use crate::table::host_helpers::host_alloc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
#[repr(C)]
struct ProbeDead {
    set: bool,
    n: u32,
    dead: *mut u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct SegmentHeapProbe {
    rel: *mut HostRel,
    seg: *mut SiftColSegmentC,
    dead: *mut ProbeDead,
    nblocks: u32,
    att: i16,
    wide: bool,
    two: bool,
}
unsafe extern "C" {
    static mut sift_col_probe_dead: i64;
}
use crate::leaf::segment_callbacks::{
    SiftR3ProbeReadKeyArgs, sift_r3_probe_check_heap, sift_r3_probe_close_rel,
    sift_r3_probe_open_rel, sift_r3_probe_read_key,
};
#[inline]
fn seg_keyed(seg: &SiftColSegmentC) -> bool {
    (seg.entry.flags & SIFT_SEG_KEYED) != 0 || seg.entry.format == SIFT_COL_FORMAT_KEYED
}
pub(crate) unsafe fn probe_ok_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let s = &*seg;
        let ncols = (*s.schema).ncols;
        if col >= 2 * ncols {
            return Ok(false);
        }
        if (s.entry.flags & SIFT_SEG_DIRTY) != 0 && !cseg_dead_fits_impl(seg)? {
            return Ok(false);
        }
        let d = &*(*s.schema).cols.add((col % ncols) as usize);
        if d.attno < 1 || !sift_cgord_leaf_ok(s.schema, d) {
            return Ok(false);
        }
        let (mut hatt, mut hrel) = (0i16, 0u32);
        let ok = host_out(false, |output, err| {
            sift_r3_probe_check_heap(
                s.index, d.attno, d.col_type, &mut hatt, &mut hrel, output, err,
            )
        })?;
        if hatt > 0 {
            (*g).hatt = hatt;
            (*g).hrel = hrel;
        }
        Ok(ok)
    }
}
fn probe_dead_for(pr: &SegmentHeapProbe, blk: u32) -> Result<*const ProbeDead, SiftError> {
    unsafe {
        let seg = pr.seg;
        let s = &*seg;
        let keyed = seg_keyed(s);
        let u = if keyed {
            0
        } else {
            sift_r3_cseg_unit_of_sb(seg, blk >> SIFT_SB_SHIFT)
        };
        if u >= s.nsb {
            return Ok(ptr::null());
        }
        let end = if keyed { s.nsb } else { u + 1 };
        let d = &mut *pr.dead.add(u as usize);
        if d.set {
            return Ok(d as *const ProbeDead);
        }
        let mut room = 0u32;
        for k in u..end {
            if !cseg_unit_dead_impl(seg, k, s.mcxt, &mut d.dead, &mut d.n, &mut room)? {
                return Err(seg_corrupt(format!("The head of unit {k} cannot be read.")));
            }
        }
        if keyed && d.n > 1 {
            core::slice::from_raw_parts_mut(d.dead, d.n as usize).sort_unstable();
        }
        sift_col_probe_dead += i64::from(d.n);
        d.set = true;
        Ok(d as *const ProbeDead)
    }
}
pub(crate) unsafe fn probe_open_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let (gr, s) = (&mut *g, &*seg);
        let mut rel = ptr::null_mut();
        let nblocks = host_out(0u32, |output, err| {
            sift_r3_probe_open_rel(gr.hrel, &mut rel, output, err)
        })?;
        if rel.is_null() {
            return Ok(ptr::null_mut());
        }
        let dead = if (s.entry.flags & SIFT_SEG_DIRTY) != 0 {
            if gr.pdead.is_null() {
                let count = if seg_keyed(s) { 1 } else { s.nsb as usize };
                gr.pdead =
                    host_alloc(s.mcxt, count.max(1) * size_of::<ProbeDead>(), 8, true).cast();
            }
            gr.pdead.cast::<ProbeDead>()
        } else {
            ptr::null_mut()
        };
        let ncols = (*s.schema).ncols;
        let d = &*(*s.schema).cols.add((col % ncols) as usize);
        let two = d.col_type == SIFT_COLT_INT2;
        let wide = !two && d.col_type != SIFT_COLT_INT4 && d.col_type != SIFT_COLT_DATE;
        let pr = Box::new(SegmentHeapProbe {
            rel,
            seg,
            dead,
            nblocks,
            att: gr.hatt,
            wide,
            two,
        });
        Ok(Box::into_raw(pr).cast())
    }
}
pub unsafe fn probe_close_impl(h: *mut SegmentHeapProbe) -> Result<(), SiftError> {
    if h.is_null() {
        return Ok(());
    }
    let pr = unsafe { Box::from_raw(h.cast::<SegmentHeapProbe>()) };
    unsafe { sift_r3_probe_close_rel(pr.rel) }
}
pub(crate) unsafe fn probe_key_impl(
    h: *mut SegmentHeapProbe,
    addr: u64,
    key: *mut i64,
) -> Result<bool, SiftError> {
    unsafe {
        let pr = &*h.cast::<SegmentHeapProbe>();
        let blk = (addr >> 16) as u32;
        if blk >= pr.nblocks {
            return Ok(false);
        }
        if !pr.dead.is_null() {
            let d = probe_dead_for(pr, blk)?;
            if !d.is_null() {
                let dr = &*d;
                if dr.n > 0 {
                    let slice = core::slice::from_raw_parts(dr.dead, dr.n as usize);
                    if slice.binary_search(&addr).is_ok() {
                        return Ok(false);
                    }
                }
            }
        }
        let off = (addr & 0xFFFF) as u16;
        host_out(false, |output, err| {
            sift_r3_probe_read_key(SiftR3ProbeReadKeyArgs {
                rel: pr.rel,
                blk,
                off,
                att: pr.att,
                wide: pr.wide,
                two: pr.two,
                key_out: key,
                ok_out: output,
                err,
            })
        })
    }
}
pub(crate) unsafe fn sift_rs_probe_ok(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = unsafe { probe_ok_impl(seg, g, col)? };
    *out = ok;
    Ok(())
}
pub(crate) unsafe fn sift_rs_probe_open(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let h = unsafe { probe_open_impl(seg, g, col)? };
    *out = h;
    Ok(())
}
pub use self::probe_close_impl as sift_rs_probe_close;
pub unsafe fn sift_rs_probe_key(
    h: *mut c_void,
    addr: u64,
    key: *mut i64,
    out: &mut bool,
) -> Result<(), SiftError> {
    let ok = unsafe { probe_key_impl(h.cast(), addr, key)? };
    *out = ok;
    Ok(())
}
