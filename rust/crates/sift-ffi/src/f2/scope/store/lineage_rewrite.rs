//! Live Rust FFI implementation replacing
//! `src/col/f2/scope/lineage_handoff_rewrite.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::CSiftScopeSection;
use super::lineage_remap::CSiftScopeGenSwap;
use crate::ffi_guard;

const LINEAGE_COPY_CHUNK: usize = 32768;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_ENT_ROUTE_PARTS_MAGIC;

/// Exact C ABI layout of `SiftEntRoutePartTriple` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftEntRoutePartTriple {
    pub entity_idx: u32,
    pub home_idx: u32,
    pub part_idx: u32,
}

/// Exact C ABI layout of `SiftEntRoutePartsHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftEntRoutePartsHdr {
    pub magic: u32,
    pub nparts: u32,
    pub nentries: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CSiftEntRoutePartTriple>() == 12);
const _: () = assert!(size_of::<CSiftEntRoutePartsHdr>() == 16);

use super::handoff_rt::{
    sift_f2b_hook_ent_route_invariant, sift_f2b_hook_ent_route_rewrite_hdr,
    sift_f2b_hook_handoff_build_object_run, sift_f2b_hook_handoff_plan_swaps,
    sift_f2b_hook_handoff_rewrite_mpost_run, sift_f2b_hook_scope_write_pad,
};
use super::pg_leaf::sift_f2b_hook_bytes_read;
use super::pg_leaf::sift_f2b_hook_scope_write;

fn copy_section_stream(
    out: *mut c_void,
    src: *const CSiftScopeSection,
    mut off: u64,
    mut len: u64,
) -> Result<(), sift_host::SiftError> {
    let mut buf = vec![0u8; LINEAGE_COPY_CHUNK];
    while len > 0 {
        let take = len.min(buf.len() as u64);
        crate::guard::host_try(|eb| {
            // SAFETY: reads `take` bytes from `src`.
            unsafe { sift_f2b_hook_bytes_read(src, off, take, buf.as_mut_ptr() as *mut c_void, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: appends `take` bytes to `out`.
            unsafe { sift_f2b_hook_scope_write(out, buf.as_ptr() as *const c_void, take, eb) }
        })?;
        off += take;
        len -= take;
    }
    Ok(())
}

fn resolve_gen(swaps: &[CSiftScopeGenSwap], mut gen_id: u64) -> u64 {
    for _ in 0..swaps.len() {
        let mut moved = false;
        for sw in swaps {
            if sw.old_gen == gen_id {
                gen_id = sw.new_gen;
                moved = true;
                break;
            }
        }
        if !moved {
            break;
        }
    }
    gen_id
}

fn read_typed_vec<T: Copy + Default>(
    sec: *const CSiftScopeSection,
    off: u64,
    n: usize,
) -> Result<Vec<T>, sift_host::SiftError> {
    let mut v = vec![T::default(); n];
    if n > 0 {
        super::call_eb(|eb| {
            // SAFETY: reads `n` plain `#[repr(C)]` items inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_bytes_read(
                    sec,
                    off,
                    (n * size_of::<T>()) as u64,
                    v.as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;
    }
    Ok(v)
}

/// Replaces `sift_f2s_handoff_rewrite_ent_route`
/// (`src/col/f2/scope/lineage_handoff_rewrite.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_rewrite_ent_route(
    out: *mut c_void,
    old_sec: *const CSiftScopeSection,
    plan: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut swaps_ptr: *const CSiftScopeGenSwap = ptr::null();
        let mut nswaps = 0u32;
        let mut new_max_gen = 0u64;
        // SAFETY: reads gen swap table and `new_max_gen` from `plan`.
        unsafe {
            sift_f2b_hook_handoff_plan_swaps(plan, &mut swaps_ptr, &mut nswaps, &mut new_max_gen);
        }
        let swaps = if nswaps > 0 && !swaps_ptr.is_null() {
            // SAFETY: `swaps_ptr` has `nswaps` elements.
            unsafe { slice::from_raw_parts(swaps_ptr, nswaps as usize) }
        } else {
            &[]
        };
        let mut base_len = 0u64;
        let mut has_parts = false;
        let mut hdr_size = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: reads and writes updated `SiftEntRouteHeader`.
            unsafe {
                sift_f2b_hook_ent_route_rewrite_hdr(
                    out,
                    old_sec,
                    new_max_gen,
                    &mut base_len,
                    &mut has_parts,
                    &mut hdr_size,
                    eb,
                )
            }
        })?;
        if hdr_size == 0 {
            // SAFETY: `old_sec` is valid.
            let sec_len = unsafe { (*old_sec).len };
            return copy_section_stream(out, old_sec, 0, sec_len);
        }
        if base_len > hdr_size {
            copy_section_stream(out, old_sec, hdr_size, base_len - hdr_size)?;
        }
        if !has_parts {
            return Ok(());
        }
        let mut ph = CSiftEntRoutePartsHdr::default();
        crate::guard::host_try(|eb| {
            // SAFETY: reads `SiftEntRoutePartsHdr`.
            unsafe {
                sift_f2b_hook_bytes_read(
                    old_sec,
                    base_len,
                    size_of::<CSiftEntRoutePartsHdr>() as u64,
                    &raw mut ph as *mut c_void,
                    eb,
                )
            }
        })?;
        let gens_off = base_len + size_of::<CSiftEntRoutePartsHdr>() as u64;
        let triples_off = gens_off + u64::from(ph.nparts) * size_of::<u64>() as u64;
        let np = ph.nparts as usize;
        let old_gens: Vec<u64> = read_typed_vec(old_sec, gens_off, np)?;
        let mapped: Vec<u64> = old_gens.iter().map(|&g| resolve_gen(swaps, g)).collect();
        let mut new_gens = mapped.clone();
        new_gens.sort_unstable();
        new_gens.dedup();
        let mut old_to_new = Vec::with_capacity(np);
        for &mg in &mapped {
            match new_gens.binary_search(&mg) {
                Ok(idx) => old_to_new.push(idx as u32),
                Err(_) => {
                    return crate::guard::host_try(|eb| {
                        // SAFETY: raises `SIFT_INVARIANT`.
                        unsafe {
                            sift_f2b_hook_ent_route_invariant(
                                c"handoff ent_route: resolved part_gen missing".as_ptr(),
                                eb,
                            )
                        }
                    });
                }
            }
        }
        let nent = ph.nentries as usize;
        let mut triples: Vec<CSiftEntRoutePartTriple> = read_typed_vec(old_sec, triples_off, nent)?;
        for t in &mut triples {
            if t.part_idx >= ph.nparts {
                return crate::guard::host_try(|eb| {
                    // SAFETY: raises `SIFT_INVARIANT`.
                    unsafe {
                        sift_f2b_hook_ent_route_invariant(
                            c"handoff ent_route: part_idx out of range".as_ptr(),
                            eb,
                        )
                    }
                });
            }
            t.part_idx = old_to_new[t.part_idx as usize];
        }
        triples.sort_unstable();
        triples.dedup();
        let out_ph = CSiftEntRoutePartsHdr {
            magic: SIFT_ENT_ROUTE_PARTS_MAGIC,
            nparts: new_gens.len() as u32,
            nentries: triples.len() as u32,
            pad: 0,
        };
        super::scope_write_slice(out, &[out_ph])?;
        super::scope_write_slice(out, &new_gens)?;
        super::scope_write_slice(out, &triples)?;
        crate::guard::host_try(|eb| {
            // SAFETY: pads output to 8-byte boundary.
            unsafe { sift_f2b_hook_scope_write_pad(out, eb) }
        })
    })
}

/// Replaces `sift_f2s_handoff_rewrite_mpost`
/// (`src/col/f2/scope/lineage_handoff_rewrite.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_rewrite_mpost(
    out: *mut c_void,
    old: *const c_void,
    plan: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: rewrites member postings layout hashes inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_handoff_rewrite_mpost_run(out, old, plan, eb) }
        })
    })
}

/// Replaces `sift_f2s_handoff_build_object`
/// (`src/col/f2/scope/lineage_handoff_rewrite.c`).
///
/// # Safety
/// All pointers must be valid (`summary`, `new_hdr_out`, `need_rewrite_out` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_handoff_build_object(
    old: *const c_void,
    plan: *const c_void,
    summary: *const c_void,
    sw: *mut c_void,
    new_hdr_out: *mut c_void,
    need_rewrite_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: streams and rewrites sections of the scope object inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_handoff_build_object_run(
                    old,
                    plan,
                    summary,
                    sw,
                    new_hdr_out,
                    need_rewrite_out,
                    eb,
                )
            }
        })
    })
}
