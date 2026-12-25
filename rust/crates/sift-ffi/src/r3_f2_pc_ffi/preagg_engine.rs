//! Live C-ABI cutover replacing `src/col/f2/preagg/engine.c` and
//! `src/col/f2/preagg/v2_budget.c`, backed by `sift-f2-preagg`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::preagg_soa::sift_preagg_soa_try_skip;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::ffi_guard;

use super::preagg_v2_read::ensure_granule_dir_impl;
use super::preagg_v2_wire::{
    CPreaggPart, SIFT_PAG_WIRE_SOA, gran_wire_range, is_byte_dir, preagg_read_bytes,
};

const OFF_RSPEC_BOUND_MASK: usize = 22;
const OFF_RSPEC_MAX_STORED_WORK: usize = 792;
const OFF_RSPEC_CELL_WORK: usize = 800;
const OFF_RSPEC_SLICE_WLEN: usize = 816;
const OFF_RSPEC_BUDGET_WORK: usize = 824;
const OFF_RSPEC_BUDGET_ALL_BLOCKS: usize = 832;

/// C-ABI mirror of `SiftPreaggSlot` in `src/col/f2/preagg/engine.c` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggSlot {
    pub hash: u64,
    pub group: u64,
}

const _: () = assert!(size_of::<CPreaggSlot>() == 16);

/// C-ABI mirror of `SiftPreaggEngine` in `src/col/f2/preagg/engine.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggEngine {
    pub cx: *mut c_void,
    pub slots: *mut CPreaggSlot,
    pub capacity: u64,
    pub ngroups: u64,
    pub last_hash: u64,
    pub last_group: u64,
}

const _: () = assert!(size_of::<CPreaggEngine>() == 48);

pub type KeyEqualFn = unsafe extern "C" fn(key: *const c_void, group: u64) -> bool;
pub type GroupInitFn = unsafe extern "C" fn(key: *const c_void, group: u64);

/// Pre-read stored-work budget check for `SEC_PREAGG` granules (replaces `v2_budget.c`).
///
/// # Safety
/// `rel`, `pp`, `spec`, and `out_exceeded` must satisfy `sift_preagg_gran_exceeds_budget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_gran_exceeds_budget(
    rel: *mut c_void,
    pp: *const CPreaggPart,
    cube: core::ffi::c_int,
    g: u32,
    spec: *const c_void,
    out_exceeded: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_exceeded` is writable.
        unsafe { out_exceeded.write(false) };
        if spec.is_null() {
            return Ok(());
        }
        // SAFETY: `spec` is a valid `SiftPreaggReadSpec`.
        let max_work = unsafe {
            spec.cast::<u8>()
                .add(OFF_RSPEC_MAX_STORED_WORK)
                .cast::<f64>()
                .read()
        };
        if max_work <= 0.0 {
            return Ok(());
        }
        // SAFETY: `pp` is valid.
        let p = unsafe { &*pp };
        let cd: &SiftPreaggCubeDesc = &p.cube[cube as usize];
        // SAFETY: `cube < p.hdr.ncubes` within `p.read`.
        let r = unsafe { &mut *p.read.add(cube as usize) };
        if g >= p.hdr.ngranules {
            return Err(SiftError::CorruptIndex {
                msg: "The pre-aggregate section of a part is damaged: a granule number.".to_owned(),
                detail: String::new(),
            });
        }
        ensure_granule_dir_impl(rel, p, cd, r)?;
        let (from, to) = gran_wire_range(cd, p.wire_layout, r.dir, g);
        let wlen = to.saturating_sub(from);
        if wlen == 0 {
            return Ok(());
        }
        // SAFETY: `spec` is a valid `SiftPreaggReadSpec`.
        let slice_wlen_ptr = unsafe {
            spec.cast::<u8>()
                .add(OFF_RSPEC_SLICE_WLEN)
                .cast::<*mut u64>()
                .read()
        };
        if !slice_wlen_ptr.is_null() {
            // SAFETY: caller passed writable `slice_wlen`.
            unsafe { slice_wlen_ptr.write(wlen) };
        }
        if !is_byte_dir(p.wire_layout) {
            // SAFETY: `r.dir` holds `p.hdr.ngranules + 1` entries.
            let ncells = unsafe { *r.dir.add((g + 1) as usize) - *r.dir.add(g as usize) };
            // SAFETY: `spec` is valid.
            let cell_work = unsafe {
                spec.cast::<u8>()
                    .add(OFF_RSPEC_CELL_WORK)
                    .cast::<f64>()
                    .read()
            };
            let work = (ncells as f64) * cell_work;
            if ncells >= 64 && work >= max_work {
                // SAFETY: `spec` is valid.
                unsafe {
                    let bw = spec
                        .cast::<u8>()
                        .add(OFF_RSPEC_BUDGET_WORK)
                        .cast::<*mut f64>()
                        .read();
                    if !bw.is_null() {
                        bw.write(work);
                    }
                    let bab = spec
                        .cast::<u8>()
                        .add(OFF_RSPEC_BUDGET_ALL_BLOCKS)
                        .cast::<*mut bool>()
                        .read();
                    if !bab.is_null() {
                        bab.write(true);
                    }
                    out_exceeded.write(true);
                }
            }
            return Ok(());
        }
        if p.wire_layout == SIFT_PAG_WIRE_SOA {
            let _bound_mask = unsafe {
                // SAFETY: `spec` is valid.
                spec.cast::<u8>()
                    .add(OFF_RSPEC_BOUND_MASK)
                    .cast::<u16>()
                    .read()
            };
            let mut peek = [0u8; 256];
            let (hdr_ptr, hdr_len) = if !r.span.is_null() && from >= r.from && to <= r.to {
                // SAFETY: `[from, to)` lies inside `r.span->data`.
                let base = unsafe { r.span.cast::<u8>().add(24).add((from - r.from) as usize) };
                (base.cast_const(), wlen as usize)
            } else {
                let n = (wlen as usize).min(peek.len());
                preagg_read_bytes(rel, p, from, n as u64, peek.as_mut_ptr())?;
                (peek.as_ptr(), n)
            };
            let mut need = 0u32;
            let mut pruned = false;
            let mut exceeded = false;
            // SAFETY: pure Rust helper in `f2_derived_compact_ffi::preagg_soa`.
            let ok = unsafe {
                sift_preagg_soa_try_skip(
                    cd,
                    hdr_ptr,
                    hdr_len,
                    wlen,
                    spec.cast(),
                    &mut need,
                    &mut pruned,
                    &mut exceeded,
                )
            };
            if !ok {
                return Err(SiftError::CorruptIndex {
                    msg: "The pre-aggregate section of a part is damaged: the cells of a granule."
                        .to_owned(),
                    detail: String::new(),
                });
            }
            // SAFETY: `out_exceeded` is writable.
            unsafe { out_exceeded.write(exceeded) };
        }
        let _ = ptr::null::<u8>();
        Ok(())
    })
}
