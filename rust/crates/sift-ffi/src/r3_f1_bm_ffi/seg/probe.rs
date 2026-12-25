//! Format 1 compact global-order heap probe (`src/col/f1/seg/probe.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{
    SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_TIMESTAMP,
    SIFT_COLT_TIMESTAMPTZ,
};
use crate::am_table_ffi::f1_gorder_meta::sift_cgord_leaf_ok;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::r3_f1_bm_ffi::abi::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_DIRTY, SIFT_SEG_KEYED};
use crate::r3_f1_bm_ffi::seg::dead::{cseg_dead_fits_impl, cseg_unit_dead_impl};
use crate::r3_f1_bm_ffi::seg::{
    GOrdLeafC, SIFT_SB_SHIFT, SiftColSegmentC, seg_corrupt, sift_r3_cseg_unit_of_sb,
};

#[repr(C)]
struct ProbeDead {
    set: bool,
    n: u32,
    dead: *mut u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct HeapProbe {
    rel: *mut c_void,
    seg: *mut SiftColSegmentC,
    dead: *mut ProbeDead,
    nblocks: u32,
    att: i16,
    wide: bool,
    two: bool,
}

unsafe extern "C" {
    static mut sift_col_probe_dead: i64;

    fn sift_r3_probe_check_heap(
        index: *mut c_void,
        attno: i16,
        col_type: u8,
        hatt_out: *mut i16,
        hrel_out: *mut u32,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_probe_open_rel(
        hrel: u32,
        rel_out: *mut *mut c_void,
        nblocks_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_probe_close_rel(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_probe_read_key(
        rel: *mut c_void,
        blk: u32,
        off: u16,
        att: i16,
        wide: bool,
        two: bool,
        key_out: *mut i64,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
fn seg_keyed(seg: &SiftColSegmentC) -> bool {
    (seg.entry.flags & SIFT_SEG_KEYED) != 0 || seg.entry.format == SIFT_COL_FORMAT_KEYED
}

/// Rust implementation of `probe_ok` for compact global-order blocks.
///
/// # Safety
/// `seg` and `g` must be valid pointers.
pub(crate) unsafe fn probe_ok_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` and `seg.schema` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols };
    if col >= 2 * ncols {
        return Ok(false);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dead_fits_impl`.
    if (s.entry.flags & SIFT_SEG_DIRTY) != 0 && !unsafe { cseg_dead_fits_impl(seg)? } {
        return Ok(false);
    }
    // SAFETY: `col % ncols < ncols`.
    let d = unsafe { &*(*s.schema).cols.add((col % ncols) as usize) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_ok`.
    if d.attno < 1 || !unsafe { sift_cgord_leaf_ok(s.schema, d) } {
        return Ok(false);
    }
    match d.col_type {
        SIFT_COLT_INT2
        | SIFT_COLT_INT4
        | SIFT_COLT_INT8
        | SIFT_COLT_DATE
        | SIFT_COLT_TIMESTAMP
        | SIFT_COLT_TIMESTAMPTZ => {}
        _ => return Ok(false),
    }
    let mut hatt = 0i16;
    let mut hrel = 0u32;
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: validates heap relation and attribute type via PG relcache hook.
        unsafe {
            sift_r3_probe_check_heap(
                s.index, d.attno, d.col_type, &mut hatt, &mut hrel, &mut ok, eb,
            )
        }
    })?;
    if hatt > 0 {
        // SAFETY: `g` is valid.
        unsafe {
            (*g).hatt = hatt;
            (*g).hrel = hrel;
        }
    }
    Ok(ok)
}

unsafe fn probe_dead_for(pr: &HeapProbe, blk: u32) -> Result<*const ProbeDead, SiftError> {
    // SAFETY: `pr.seg` is valid.
    let seg = pr.seg;
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    let keyed = seg_keyed(s);
    let u = if keyed {
        0
    } else {
        // SAFETY: computes unit of `blk >> SIFT_SB_SHIFT`.
        unsafe { sift_r3_cseg_unit_of_sb(seg, blk >> SIFT_SB_SHIFT) }
    };
    if u >= s.nsb {
        return Ok(ptr::null());
    }
    let end = if keyed { s.nsb } else { u + 1 };
    // SAFETY: `pr.dead` has `1` (keyed) or `s.nsb` entries.
    let d = unsafe { &mut *pr.dead.add(u as usize) };
    if d.set {
        return Ok(d as *const ProbeDead);
    }
    let mut room = 0u32;
    for k in u..end {
        // SAFETY: collects dead TIDs of unit `k` into `d.dead`.
        if !unsafe { cseg_unit_dead_impl(seg, k, s.mcxt, &mut d.dead, &mut d.n, &mut room)? } {
            return Err(seg_corrupt(format!("The head of unit {k} cannot be read.")));
        }
    }
    if keyed && d.n > 1 {
        // SAFETY: `d.dead` has `d.n` valid entries.
        unsafe { core::slice::from_raw_parts_mut(d.dead, d.n as usize) }.sort_unstable();
    }
    // SAFETY: single-threaded PG backend counter.
    unsafe { sift_col_probe_dead += i64::from(d.n) };
    d.set = true;
    Ok(d as *const ProbeDead)
}

pub(crate) unsafe fn probe_open_impl(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `g` and `seg` are valid.
    let gr = unsafe { &mut *g };
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    let mut rel: *mut c_void = ptr::null_mut();
    let mut nblocks = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: opens heap relation by Oid.
        unsafe { sift_r3_probe_open_rel(gr.hrel, &mut rel, &mut nblocks, eb) }
    })?;
    if rel.is_null() {
        return Ok(ptr::null_mut());
    }
    let dead = if (s.entry.flags & SIFT_SEG_DIRTY) != 0 {
        if gr.pdead.is_null() {
            let count = if seg_keyed(s) { 1 } else { s.nsb as usize };
            // SAFETY: allocates zeroed `ProbeDead` array in `s.mcxt`.
            gr.pdead =
                unsafe { host_alloc(s.mcxt, count.max(1) * size_of::<ProbeDead>(), 8, true) };
        }
        gr.pdead.cast::<ProbeDead>()
    } else {
        ptr::null_mut()
    };
    // SAFETY: `s.schema` is valid.
    let ncols = unsafe { (*s.schema).ncols };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let d = unsafe { &*(*s.schema).cols.add((col % ncols) as usize) };
    let two = d.col_type == SIFT_COLT_INT2;
    let wide = !two && d.col_type != SIFT_COLT_INT4 && d.col_type != SIFT_COLT_DATE;
    let pr = Box::new(HeapProbe {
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

pub(crate) unsafe fn probe_close_impl(h: *mut c_void) -> Result<(), SiftError> {
    if h.is_null() {
        return Ok(());
    }
    // SAFETY: `h` was allocated by `Box::into_raw` in `probe_open_impl`.
    let pr = unsafe { Box::from_raw(h.cast::<HeapProbe>()) };
    // SAFETY: closes heap relation.
    crate::guard::host_try(|eb| unsafe { sift_r3_probe_close_rel(pr.rel, eb) })
}

pub(crate) unsafe fn probe_key_impl(
    h: *mut c_void,
    addr: u64,
    key: *mut i64,
) -> Result<bool, SiftError> {
    // SAFETY: `h` is a valid `HeapProbe`.
    let pr = unsafe { &*h.cast::<HeapProbe>() };
    let blk = (addr >> 16) as u32;
    if blk >= pr.nblocks {
        return Ok(false);
    }
    if !pr.dead.is_null() {
        // SAFETY: loads or fetches dead TIDs for `blk`.
        let d = unsafe { probe_dead_for(pr, blk)? };
        if !d.is_null() {
            // SAFETY: `d` is valid.
            let dr = unsafe { &*d };
            if dr.n > 0 {
                // SAFETY: `dr.dead` has `dr.n` sorted entries.
                let slice = unsafe { core::slice::from_raw_parts(dr.dead, dr.n as usize) };
                if slice.binary_search(&addr).is_ok() {
                    return Ok(false);
                }
            }
        }
    }
    let off = (addr & 0xFFFF) as u16;
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: reads heap tuple attribute via PG buffer manager.
        unsafe {
            sift_r3_probe_read_key(pr.rel, blk, off, pr.att, pr.wide, pr.two, key, &mut ok, eb)
        }
    })?;
    Ok(ok)
}

/// FFI entrypoint for `probe_ok`.
///
/// # Safety
/// `seg`, `g`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_probe_ok(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `g` are valid.
        let ok = unsafe { probe_ok_impl(seg, g, col)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `probe_open`.
///
/// # Safety
/// `seg`, `g`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_probe_open(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `g` are valid.
        let h = unsafe { probe_open_impl(seg, g, col)? };
        // SAFETY: `out` is valid.
        unsafe { *out = h };
        Ok(())
    })
}

/// FFI entrypoint for `probe_close`.
///
/// # Safety
/// `h` must be from `sift_rs_probe_open`; `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_probe_close(h: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `h` is valid.
        unsafe { probe_close_impl(h) }
    })
}

/// FFI entrypoint for `probe_key`.
///
/// # Safety
/// `h`, `key`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_probe_key(
    h: *mut c_void,
    addr: u64,
    key: *mut i64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `h` and `key` are valid.
        let ok = unsafe { probe_key_impl(h, addr, key)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}
