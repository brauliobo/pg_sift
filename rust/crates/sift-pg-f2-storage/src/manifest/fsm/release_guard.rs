use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::fsm::core::release_guard_check_batch;
use crate::f2::manifest::fsm::rt_release::{alloc_meta_page_top, release_unpublished_quiet, single_blocks};
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::fsm::tree::{check_unheld, release_quiet};
use crate::f2::manifest::page::Page;
use crate::manifest::fm::{release_part_quiet, sift_r3_fsm_testing_assert_enabled};
use crate::manifest::{INVALID_BLOCK_NUMBER, sift_r3_pfree, try_alloc, try_realloc};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::coalesce::ReleaseCheck;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::xact;
use sift_pg_base::pg::xact::hold_interrupts;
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
    rel: *mut HostRel,
    cx: *mut HostMemCtx,
    ext: *mut CSiftExtent,
    next: c_int,
    cap_ext: c_int,
    ext_inline: [CSiftExtent; SIFT_UNCOMMITTED_EXT_INLINE],
    parts: *mut CSiftUncommittedPart,
    nparts: c_int,
    cap_parts: c_int,
    part_inline: [CSiftUncommittedPart; SIFT_UNCOMMITTED_PART_INLINE],
    armed: bool,
    may_orphan: bool,
}
sift_pg_base::from_zeros!(CSiftUncommittedGuard);

impl CSiftUncommittedGuard {
    /// The extents currently tracked by this guard.
    pub fn extents(&self) -> &[CSiftExtent] {
        // SAFETY: `self.ext` and `self.next` come only from `sift_uncommitted_guard_init` and `reserve_extents`.
        unsafe { opt_slice(self.ext, self.next.max(0) as usize) }
    }
    /// Number of parts currently tracked by this guard.
    pub const fn part_count(&self) -> c_int {
        self.nparts
    }
}

/// Refuses extents that overlap each other. With assertions on, also those that the space map already holds.
pub(crate) fn release_guard(rel: &HostRel, root: &Page, extents: &[CSiftExtent]) -> Result<(), SiftError> {
    let releasing = release_guard_check_batch(extents)?;
    if releasing.is_empty() || !sift_r3_fsm_testing_assert_enabled() {
        return Ok(());
    }
    check_unheld(rel, root, &ReleaseCheck::new(releasing)?)
}
/// # Safety
/// `ext` points to `n` extents, or is null.
pub unsafe fn sift_fsm_release_quiet(rel: Option<&HostRel>, ext: *const CSiftExtent, n: c_int, safexid: u64) {
    // SAFETY: as the caller promises.
    if let (Some(rel), extents @ [_, ..]) = (rel, unsafe { opt_slice(ext, n.max(0) as usize) }) {
        release_quiet(rel, extents, safexid);
    }
}
pub unsafe extern "C" fn sift_fsm_release_blocks_quiet(rel: Option<&HostRel>, blocks: *const u32, n: c_int) {
    // SAFETY: C passes a count and as many blocks, or a null pointer.
    if let (Some(rel), blocks) = (rel, unsafe { opt_slice(blocks, n.max(0) as usize) }) {
        release_unpublished_quiet(rel, &mut single_blocks(blocks));
    }
}
pub fn sift_fsm_release_part_quiet(rel: Option<&HostRel>, header_blk: u32, part_gen: u64, part_id: u32) {
    if let Some(rel) = rel.filter(|_| header_blk != INVALID_BLOCK_NUMBER) {
        release_part_quiet(rel, header_blk, part_gen, part_id);
    }
}
pub unsafe extern "C" fn sift_uncommitted_guard_init(g: *mut CSiftUncommittedGuard, rel: *mut HostRel) {
    let guard = unsafe { &mut *g };
    *guard = sift_pg_base::zero::FromZeros::new_zeroed();
    guard.rel = rel;
    guard.cx = xact::current_context();
    guard.ext = guard.ext_inline.as_mut_ptr();
    guard.cap_ext = SIFT_UNCOMMITTED_EXT_INLINE as i32;
    guard.parts = guard.part_inline.as_mut_ptr();
    guard.cap_parts = SIFT_UNCOMMITTED_PART_INLINE as i32;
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
    unsafe {
        if cur + add <= *cap {
            return Ok(());
        }
        if cx.is_null() || (*slot).is_null() {
            return Err(SiftError::invariant("uninitialized uncommitted guard"));
        }
        let ncap = (*cap * 2).max(cur + add);
        let bytes = (ncap as usize) * size_of::<T>();
        let nv: *mut T = if ptr::eq(*slot, inline_ptr) {
            let p: *mut T = try_alloc(cx, bytes, false, false)?.cast();
            if cur > 0 {
                sift_pg_base::guard::copy_opt(*slot, p, cur.max(0) as usize);
            }
            p
        } else {
            try_realloc((*slot).cast(), bytes, false)?.cast()
        };
        *slot = nv;
        *cap = ncap;
        Ok(())
    }
}
fn reserve_extents(g: &mut CSiftUncommittedGuard, n: c_int) -> Result<(), SiftError> {
    unsafe { reserve_inline_or_heap(g.cx, &mut g.ext, g.ext_inline.as_ptr(), g.next, &mut g.cap_ext, n) }
}
fn reserve_parts(g: &mut CSiftUncommittedGuard, n: c_int) -> Result<(), SiftError> {
    unsafe { reserve_inline_or_heap(g.cx, &mut g.parts, g.part_inline.as_ptr(), g.nparts, &mut g.cap_parts, n) }
}
pub fn sift_rs_uncommitted_guard_alloc_meta(
    g: Option<&mut CSiftUncommittedGuard>,
    rel: &HostRel,
) -> Result<u32, sift_host::SiftError> {
    if let Some(guard) = g {
        reserve_extents(guard, 1)?;
        let blk = alloc_meta_page_top(rel)?;
        // SAFETY: `reserve_extents` ensured capacity for at least `guard.next + 1` extents.
        unsafe { *guard.ext.add(guard.next as usize) = CSiftExtent { start: blk, nblocks: 1 } };
        guard.next += 1;
        return Ok(blk);
    }
    alloc_meta_page_top(rel)
}
pub fn sift_rs_uncommitted_guard_track_extents(
    g: Option<&mut CSiftUncommittedGuard>,
    ext: &[CSiftExtent],
) -> Result<(), SiftError> {
    let Some(guard) = g.filter(|guard| guard.armed && !ext.is_empty()) else {
        return Ok(());
    };
    let n = ext.len() as c_int;
    guard.may_orphan = true;
    reserve_extents(guard, n)?;
    guard.may_orphan = false;
    // SAFETY: `reserve_extents` ensured capacity for `n` additional extents.
    unsafe { sift_pg_base::guard::copy_opt(ext.as_ptr(), guard.ext.add(guard.next as usize), ext.len()) };
    guard.next += n;
    Ok(())
}
#[inline]
fn desc_u32(desc: &[u8; SIFT_PART_DESC_SIZE], off: usize) -> u32 {
    u32::from_ne_bytes(desc[off..off + 4].try_into().unwrap_or([0; 4]))
}
#[inline]
fn desc_u64(desc: &[u8; SIFT_PART_DESC_SIZE], off: usize) -> u64 {
    u64::from_ne_bytes(desc[off..off + 8].try_into().unwrap_or([0; 8]))
}
pub fn sift_rs_uncommitted_guard_track_blocks(
    g: Option<&mut CSiftUncommittedGuard>,
    blks: &[u32],
) -> Result<(), sift_host::SiftError> {
    let Some(guard) = g.filter(|guard| guard.armed && !blks.is_empty()) else {
        return Ok(());
    };
    for &blk in blks {
        if blk != INVALID_BLOCK_NUMBER {
            sift_rs_uncommitted_guard_track_extents(Some(guard), &[CSiftExtent { start: blk, nblocks: 1 }])?;
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_rs_uncommitted_guard_track_part(
    g: *mut CSiftUncommittedGuard,
    d: *const u8,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            if g.is_null() || d.is_null() {
                return Ok(());
            }
            let (guard, desc) = (&mut *g, &*d.cast::<[u8; SIFT_PART_DESC_SIZE]>());
            if !guard.armed {
                return Ok(());
            }
            let header_blk = desc_u32(desc, SIFT_PART_DESC_HEADER_BLK_OFF);
            let ext_flags = desc[SIFT_PART_DESC_EXT_FLAGS_OFF];
            if header_blk == INVALID_BLOCK_NUMBER || (ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                return Ok(());
            }
            guard.may_orphan = true;
            reserve_parts(guard, 1)?;
            guard.may_orphan = false;
            let slot = &mut *guard.parts.add(guard.nparts as usize);
            slot.desc = *desc;
            slot.part_id = part_id;
            slot._pad = 0;
            guard.nparts += 1;
            Ok(())
        })
    }
}
pub fn sift_rs_uncommitted_guard_transfer(
    dst: Option<&mut CSiftUncommittedGuard>,
    src: Option<&mut CSiftUncommittedGuard>,
) -> Result<(), SiftError> {
    let Some(s) = src.filter(|s| s.armed) else {
        return Ok(());
    };
    let Some(d) = dst.filter(|d| d.armed) else {
        unsafe { sift_uncommitted_guard_disarm(s) };
        return Ok(());
    };
    if s.next > 0 {
        reserve_extents(d, s.next)?;
    }
    if s.nparts > 0 {
        reserve_parts(d, s.nparts)?;
    }
    // SAFETY: `reserve_extents` and `reserve_parts` ensured capacity on `d`.
    unsafe {
        if s.next > 0 {
            sift_pg_base::guard::copy_opt(s.ext, d.ext.add(d.next as usize), s.next.max(0) as usize);
            d.next += s.next;
        }
        if s.nparts > 0 {
            sift_pg_base::guard::copy_opt(s.parts, d.parts.add(d.nparts as usize), s.nparts.max(0) as usize);
            d.nparts += s.nparts;
        }
        d.may_orphan |= s.may_orphan;
        sift_uncommitted_guard_disarm(s);
    }
    Ok(())
}
pub unsafe extern "C" fn sift_uncommitted_guard_disarm(g: *mut CSiftUncommittedGuard) {
    unsafe {
        let Some(guard) = g.as_mut() else {
            return;
        };
        guard.armed = false;
        guard.may_orphan = false;
        if !guard.ext.is_null() && !ptr::eq(guard.ext, guard.ext_inline.as_ptr()) {
            sift_r3_pfree(guard.ext);
        }
        if !guard.parts.is_null() && !ptr::eq(guard.parts, guard.part_inline.as_ptr()) {
            sift_r3_pfree(guard.parts);
        }
        (guard.ext, guard.parts, guard.next, guard.nparts) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
    }
}
pub unsafe extern "C" fn sift_uncommitted_guard_abort_quiet(g: *mut CSiftUncommittedGuard) {
    unsafe {
        let Some(guard) = g.as_mut().filter(|guard| guard.armed) else {
            return;
        };
        guard.armed = false;
        if let Some(rel) = guard.rel.as_ref() {
            if guard.may_orphan {
                note_orphans(rel);
            }
            release_unpublished_quiet(rel, &mut guard.extents().to_vec());
            for p in opt_slice(guard.parts, guard.nparts.max(0) as usize) {
                let blk = desc_u32(&p.desc, SIFT_PART_DESC_HEADER_BLK_OFF);
                sift_fsm_release_part_quiet(Some(rel), blk, desc_u64(&p.desc, SIFT_PART_DESC_PART_GEN_OFF), p.part_id);
            }
        }
        sift_uncommitted_guard_disarm(g);
    }
}
pub unsafe extern "C" fn sift_uncommitted_guard_finish(g: *mut CSiftUncommittedGuard, committed: bool) {
    let _held = hold_interrupts();
    unsafe {
        if committed {
            sift_uncommitted_guard_disarm(g)
        } else {
            sift_uncommitted_guard_abort_quiet(g)
        };
    }
}
