//! Live C-ABI cutover replacing `src/core/f2/fsm/release_guard.c`.
//!
//! Release guard validation (`sift_fsm_release_guard`), quiet release unwind
//! wrappers, and unified `SiftUncommittedGuard` tracking for write-then-commit
//! paths.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_REMOTE;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_fsm::coalesce::release_guard_check_unheld;
use sift_f2_fsm::wire::SiftFsmExtent;
use sift_host::{BlockNo, ExtentRange, SiftError};

use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::fsm_core::sift_rs_fsm_release_guard_check_batch;
use crate::f2_fsm_manifest_ffi::fsm_rt_r3::{collect_held, release_quiet};
use crate::f2_fsm_manifest_ffi::fsm_rt_release::{
    alloc_meta_page_top_inner, sift_fsm_release_unpublished_blocks_quiet,
    sift_fsm_release_unpublished_quiet,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans;
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_rel_locator;
use crate::ffi_guard;

use super::{INVALID_BLOCK_NUMBER, r3_alloc, r3_realloc, sift_r3_current_mcxt, sift_r3_pfree};

const SIFT_UNCOMMITTED_EXT_INLINE: usize = 8;
const SIFT_UNCOMMITTED_PART_INLINE: usize = 4;
const SIFT_PART_DESC_SIZE: usize = 312;
const SIFT_PART_DESC_HEADER_BLK_OFF: usize = 12;
const SIFT_PART_DESC_PART_GEN_OFF: usize = 0;
const SIFT_PART_DESC_EXT_FLAGS_OFF: usize = 9;
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUncommittedPart {
    pub desc: [u8; SIFT_PART_DESC_SIZE],
    pub part_id: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CSiftUncommittedPart>() == 320);

#[repr(C)]
#[derive(Debug)]
pub struct CSiftUncommittedGuard {
    pub rel: *mut c_void,
    pub cx: *mut HostMemCtx,
    pub ext: *mut CSiftExtent,
    pub next: c_int,
    pub cap_ext: c_int,
    pub ext_inline: [CSiftExtent; SIFT_UNCOMMITTED_EXT_INLINE],
    pub parts: *mut CSiftUncommittedPart,
    pub nparts: c_int,
    pub cap_parts: c_int,
    pub part_inline: [CSiftUncommittedPart; SIFT_UNCOMMITTED_PART_INLINE],
    pub armed: bool,
    pub may_orphan: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CExtVec {
    pub v: *mut SiftFsmExtent,
    pub n: usize,
    pub max: usize,
}

use super::fm_leaf::{
    sift_r3_fsm_release_part_quiet, sift_r3_fsm_testing_assert_enabled, sift_r3_hold_interrupts,
    sift_r3_resume_interrupts,
};

/// FFI entrypoint for `sift_fsm_release_guard`.
///
/// # Safety
/// `rel`, `root`, `ext` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_release_guard(
    rel: *mut c_void,
    root: *const u8,
    ext: *const CSiftExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_fsm_release_guard_check_batch(ext, n, eb) }
        })?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if unsafe { sift_r3_fsm_testing_assert_enabled() } && n > 0 {
            let mut held = CExtVec {
                v: ptr::null_mut(),
                n: 0,
                max: 0,
            };
            if let Err(e) = unsafe { collect_held(rel, root, &mut held) } {
                if !held.v.is_null() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_pfree(held.v.cast()) };
                }
                return Err(e);
            }
            let slice = if held.n == 0 {
                &[]
            } else {
                // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                unsafe { core::slice::from_raw_parts(held.v, held.n) }
            };
            // SAFETY: caller guarantees `ext` has `n` readable entries.
            let ext_slice = unsafe { core::slice::from_raw_parts(ext, n as usize) };
            let held_ranges: Vec<ExtentRange> = slice
                .iter()
                .filter_map(|h| ExtentRange::new(BlockNo::new(h.start), h.nblocks).ok())
                .collect();
            let check_ranges: Vec<ExtentRange> = ext_slice
                .iter()
                .filter_map(|e| ExtentRange::new(BlockNo::new(e.start), e.nblocks).ok())
                .collect();
            let check_res = release_guard_check_unheld(&check_ranges, &held_ranges);
            if !held.v.is_null() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_pfree(held.v.cast()) };
            }
            check_res?;
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_fsm_release_quiet`.
///
/// # Safety
/// `rel` and `ext` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_quiet(
    rel: *mut c_void,
    ext: *const CSiftExtent,
    n: c_int,
    safexid: u64,
) {
    if rel.is_null() || n <= 0 {
        return;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe {
        release_quiet(
            rel,
            ext,
            n,
            safexid,
            sift_r3_hold_interrupts,
            sift_r3_resume_interrupts,
        )
    };
}

/// Direct C-ABI export replacing `sift_fsm_release_blocks_quiet`.
///
/// # Safety
/// `rel` and `blocks` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_blocks_quiet(
    rel: *mut c_void,
    blocks: *const u32,
    mut n: c_int,
) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_fsm_release_unpublished_blocks_quiet(rel, blocks, &mut n) };
}

/// Direct C-ABI export replacing `sift_fsm_release_part_quiet`.
///
/// # Safety
/// `rel` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_release_part_quiet(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) {
    if rel.is_null() || header_blk == INVALID_BLOCK_NUMBER {
        return;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_fsm_release_part_quiet(rel, header_blk, part_gen, part_id) };
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_init`.
///
/// # Safety
/// `g` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_init(
    g: *mut CSiftUncommittedGuard,
    rel: *mut c_void,
) {
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::write_bytes(g, 0, 1) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let guard = unsafe { &mut *g };
    guard.rel = rel;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    guard.cx = unsafe { sift_r3_current_mcxt() };
    guard.ext = guard.ext_inline.as_mut_ptr();
    guard.cap_ext = SIFT_UNCOMMITTED_EXT_INLINE as c_int;
    guard.parts = guard.part_inline.as_mut_ptr();
    guard.cap_parts = SIFT_UNCOMMITTED_PART_INLINE as c_int;
    guard.armed = true;
}

unsafe fn reserve_inline_or_heap<T>(
    cx: *mut HostMemCtx,
    slot: &mut *mut T,
    inline_ptr: *const T,
    cur: c_int,
    cap: &mut c_int,
    add: c_int,
) -> Result<(), SiftError> {
    if cur + add <= *cap {
        return Ok(());
    }
    let ncap = (*cap * 2).max(cur + add);
    let bytes = (ncap as usize) * size_of::<T>();
    let nv: *mut T = if ptr::eq(*slot, inline_ptr) {
        // SAFETY: allocates heap copy in `cx`.
        let p: *mut T = unsafe { r3_alloc(cx, bytes, false, false)?.cast() };
        if cur > 0 {
            // SAFETY: non-overlapping copy from inline buffer to fresh heap buffer.
            unsafe { ptr::copy_nonoverlapping(*slot, p, cur as usize) };
        }
        p
    } else {
        // SAFETY: grows existing heap allocation.
        unsafe { r3_realloc((*slot).cast(), bytes, false)?.cast() }
    };
    *slot = nv;
    *cap = ncap;
    Ok(())
}

unsafe fn reserve_extents(g: &mut CSiftUncommittedGuard, n: c_int) -> Result<(), SiftError> {
    // SAFETY: grows `g.ext` inside `g.cx`.
    unsafe {
        reserve_inline_or_heap(
            g.cx,
            &mut g.ext,
            g.ext_inline.as_ptr(),
            g.next,
            &mut g.cap_ext,
            n,
        )
    }
}

unsafe fn reserve_parts(g: &mut CSiftUncommittedGuard, n: c_int) -> Result<(), SiftError> {
    // SAFETY: grows `g.parts` inside `g.cx`.
    unsafe {
        reserve_inline_or_heap(
            g.cx,
            &mut g.parts,
            g.part_inline.as_ptr(),
            g.nparts,
            &mut g.cap_parts,
            n,
        )
    }
}

/// FFI entrypoint for `sift_uncommitted_guard_alloc_meta`.
///
/// # Safety
/// `rel` and `out_blk` must be valid; `g` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_uncommitted_guard_alloc_meta(
    g: *mut CSiftUncommittedGuard,
    rel: *mut c_void,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !g.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { reserve_extents(&mut *g, 1)? };
        }
        let blk = alloc_meta_page_top_inner(rel)?;
        if !g.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let guard = unsafe { &mut *g };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *guard.ext.add(guard.next as usize) = CSiftExtent {
                    start: blk,
                    nblocks: 1,
                };
            }
            guard.next += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_blk = blk };
        Ok(())
    })
}

unsafe fn track_extents_inner(
    g: *mut CSiftUncommittedGuard,
    ext: *const CSiftExtent,
    n: c_int,
) -> Result<(), SiftError> {
    if g.is_null() || ext.is_null() || n <= 0 {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let guard = unsafe { &mut *g };
    if !guard.armed {
        return Ok(());
    }
    guard.may_orphan = true;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { reserve_extents(guard, n)? };
    guard.may_orphan = false;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(ext, guard.ext.add(guard.next as usize), n as usize);
    }
    guard.next += n;
    Ok(())
}

/// FFI entrypoint for `sift_uncommitted_guard_track_extents`.
///
/// # Safety
/// `g`, `ext`, `err` valid or null.
pub unsafe extern "C" fn sift_rs_uncommitted_guard_track_extents(
    g: *mut CSiftUncommittedGuard,
    ext: *const CSiftExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    ffi_guard!(err, { unsafe { track_extents_inner(g, ext, n) } })
}

#[inline]
fn desc_u32(desc: &[u8; SIFT_PART_DESC_SIZE], off: usize) -> u32 {
    u32::from_ne_bytes([desc[off], desc[off + 1], desc[off + 2], desc[off + 3]])
}

#[inline]
fn desc_u64(desc: &[u8; SIFT_PART_DESC_SIZE], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&desc[off..off + 8]);
    u64::from_ne_bytes(b)
}

/// FFI entrypoint for `sift_uncommitted_guard_track_blocks`.
///
/// # Safety
/// `g`, `blks`, `err` valid or null.
pub unsafe extern "C" fn sift_rs_uncommitted_guard_track_blocks(
    g: *mut CSiftUncommittedGuard,
    blks: *const u32,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes null or valid `g` and `blks[0..n]`.
        let blk_slice = unsafe {
            if g.is_null() || blks.is_null() || n <= 0 || !(*g).armed {
                return Ok(());
            }
            core::slice::from_raw_parts(blks, n as usize)
        };
        for &blk in blk_slice {
            if blk != INVALID_BLOCK_NUMBER {
                let e = CSiftExtent {
                    start: blk,
                    nblocks: 1,
                };
                // SAFETY: `g` is valid and armed.
                unsafe { track_extents_inner(g, &e, 1)? };
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_uncommitted_guard_track_part`.
///
/// # Safety
/// `g`, `d`, `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_uncommitted_guard_track_part(
    g: *mut CSiftUncommittedGuard,
    d: *const u8,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if g.is_null() || d.is_null() {
            return Ok(());
        }
        // SAFETY: caller passes valid `g` and `d` pointing to `SIFT_PART_DESC_SIZE` bytes.
        let (guard, desc) = unsafe { (&mut *g, &*d.cast::<[u8; SIFT_PART_DESC_SIZE]>()) };
        if !guard.armed {
            return Ok(());
        }
        let header_blk = desc_u32(desc, SIFT_PART_DESC_HEADER_BLK_OFF);
        let ext_flags = desc[SIFT_PART_DESC_EXT_FLAGS_OFF];
        if header_blk == INVALID_BLOCK_NUMBER || (ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
            return Ok(());
        }
        guard.may_orphan = true;
        // SAFETY: grows `guard.parts` and writes the new slot at `guard.nparts`.
        unsafe {
            reserve_parts(guard, 1)?;
            guard.may_orphan = false;
            let slot = &mut *guard.parts.add(guard.nparts as usize);
            slot.desc = *desc;
            slot.part_id = part_id;
            slot._pad = 0;
        }
        guard.nparts += 1;
        Ok(())
    })
}

/// FFI entrypoint for `sift_uncommitted_guard_transfer`.
///
/// # Safety
/// `dst`, `src`, `err` valid or null.
pub unsafe extern "C" fn sift_rs_uncommitted_guard_transfer(
    dst: *mut CSiftUncommittedGuard,
    src: *mut CSiftUncommittedGuard,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validates `src`/`dst`, copies tracked extents/parts, and disarms `src`.
        unsafe {
            if src.is_null() || !(*src).armed {
                return Ok(());
            }
            if dst.is_null() || !(*dst).armed {
                sift_uncommitted_guard_disarm(src);
                return Ok(());
            }
            let d = &mut *dst;
            let s = &*src;
            if s.next > 0 {
                reserve_extents(d, s.next)?;
            }
            if s.nparts > 0 {
                reserve_parts(d, s.nparts)?;
            }
            if s.next > 0 {
                ptr::copy_nonoverlapping(s.ext, d.ext.add(d.next as usize), s.next as usize);
                d.next += s.next;
            }
            if s.nparts > 0 {
                ptr::copy_nonoverlapping(
                    s.parts,
                    d.parts.add(d.nparts as usize),
                    s.nparts as usize,
                );
                d.nparts += s.nparts;
            }
            d.may_orphan |= s.may_orphan;
            sift_uncommitted_guard_disarm(src);
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_disarm`.
///
/// # Safety
/// `g` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_disarm(g: *mut CSiftUncommittedGuard) {
    if g.is_null() {
        return;
    }
    // SAFETY: `g` is valid; frees any heap-allocated ext/parts buffers.
    unsafe {
        let guard = &mut *g;
        guard.armed = false;
        guard.may_orphan = false;
        if !guard.ext.is_null() && !ptr::eq(guard.ext, guard.ext_inline.as_ptr()) {
            sift_r3_pfree(guard.ext.cast());
        }
        if !guard.parts.is_null() && !ptr::eq(guard.parts, guard.part_inline.as_ptr()) {
            sift_r3_pfree(guard.parts.cast());
        }
        guard.ext = ptr::null_mut();
        guard.parts = ptr::null_mut();
        guard.next = 0;
        guard.nparts = 0;
    }
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_abort_quiet`.
///
/// # Safety
/// `g` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_abort_quiet(g: *mut CSiftUncommittedGuard) {
    if g.is_null() {
        return;
    }
    // SAFETY: `g` is valid; quietly unwinds tracked extents and parts, then disarms.
    unsafe {
        let guard = &mut *g;
        if !guard.armed {
            return;
        }
        guard.armed = false;
        if guard.may_orphan && !guard.rel.is_null() {
            sift_fsm_note_orphans(sift_f2_pg_rel_locator(guard.rel));
        }
        if guard.next > 0 {
            sift_fsm_release_unpublished_quiet(guard.rel, guard.ext, &mut guard.next);
        }
        if guard.nparts > 0 {
            let parts = core::slice::from_raw_parts(guard.parts, guard.nparts as usize);
            for p in parts {
                let header_blk = desc_u32(&p.desc, SIFT_PART_DESC_HEADER_BLK_OFF);
                let part_gen = desc_u64(&p.desc, SIFT_PART_DESC_PART_GEN_OFF);
                sift_fsm_release_part_quiet(guard.rel, header_blk, part_gen, p.part_id);
            }
        }
        sift_uncommitted_guard_disarm(g);
    }
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_finish`.
///
/// # Safety
/// `g` must be valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_finish(
    g: *mut CSiftUncommittedGuard,
    committed: bool,
) {
    // SAFETY: holds interrupts across disarm/abort and resumes them.
    unsafe {
        sift_r3_hold_interrupts();
        if committed {
            sift_uncommitted_guard_disarm(g);
        } else {
            sift_uncommitted_guard_abort_quiet(g);
        }
        sift_r3_resume_interrupts();
    }
}
