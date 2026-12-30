use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::fsm::core::sift_rs_fsm_release_guard_check_batch;
use crate::f2::manifest::fsm::rt_release::{
    alloc_meta_page_top_inner, sift_fsm_release_unpublished_blocks_quiet,
    sift_fsm_release_unpublished_quiet,
};
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::fsm::tree::{collect_held, release_quiet};
use crate::f2::manifest::pg_io::sift_f2_pg_rel_locator;
use crate::manifest::{
    INVALID_BLOCK_NUMBER, sift_r3_current_mcxt, sift_r3_pfree, try_alloc, try_realloc,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::coalesce::release_guard_check_unheld;
use sift_f2_fsm::wire::SiftFsmExtent;
use sift_host::{BlockNo, ExtentRange, SiftError};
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
    pub rel: *mut HostRel,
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
sift_pg_base::from_zeros!(CSiftUncommittedGuard);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsmExtVec {
    pub v: *mut SiftFsmExtent,
    pub n: usize,
    pub max: usize,
}
use crate::manifest::fm::{
    sift_r3_fsm_release_part_quiet, sift_r3_fsm_testing_assert_enabled, sift_r3_hold_interrupts,
    sift_r3_resume_interrupts,
};
pub unsafe fn sift_rs_fsm_release_guard(
    rel: *mut HostRel,
    root: *const u8,
    ext: *const CSiftExtent,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_fsm_release_guard_check_batch(ext, n)?;
        if sift_r3_fsm_testing_assert_enabled() && n > 0 {
            let mut held = CFsmExtVec {
                v: ptr::null_mut(),
                n: 0,
                max: 0,
            };
            if let Err(e) = collect_held(rel, root, &mut held) {
                if !held.v.is_null() {
                    sift_r3_pfree(held.v);
                }
                return Err(e);
            }
            let slice = if held.n == 0 {
                &[]
            } else {
                sift_pg_base::guard::opt_slice(held.v, held.n)
            };
            let ext_slice = sift_pg_base::guard::opt_slice(ext, n.max(0) as usize);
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
                sift_r3_pfree(held.v);
            }
            check_res?;
        }
        Ok(())
    }
}
pub unsafe fn sift_fsm_release_quiet(
    rel: *mut HostRel,
    ext: *const CSiftExtent,
    n: c_int,
    safexid: u64,
) {
    if rel.is_null() || n <= 0 {
        return;
    }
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
pub unsafe extern "C" fn sift_fsm_release_blocks_quiet(
    rel: *mut HostRel,
    blocks: *const u32,
    mut n: c_int,
) {
    unsafe { sift_fsm_release_unpublished_blocks_quiet(rel, blocks, &mut n) };
}
pub unsafe fn sift_fsm_release_part_quiet(
    rel: *mut HostRel,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) {
    if rel.is_null() || header_blk == INVALID_BLOCK_NUMBER {
        return;
    }
    unsafe { sift_r3_fsm_release_part_quiet(rel, header_blk, part_gen, part_id) };
}
pub unsafe extern "C" fn sift_uncommitted_guard_init(
    g: *mut CSiftUncommittedGuard,
    rel: *mut HostRel,
) {
    unsafe {
        *g = sift_pg_base::zero::FromZeros::new_zeroed();
        let guard = &mut *g;
        guard.rel = rel;
        guard.cx = sift_r3_current_mcxt();
        guard.ext = guard.ext_inline.as_mut_ptr();
        guard.cap_ext = SIFT_UNCOMMITTED_EXT_INLINE as i32;
        guard.parts = guard.part_inline.as_mut_ptr();
        guard.cap_parts = SIFT_UNCOMMITTED_PART_INLINE as i32;
        guard.armed = true;
    }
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
fn reserve_parts(g: &mut CSiftUncommittedGuard, n: c_int) -> Result<(), SiftError> {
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
pub unsafe fn sift_rs_uncommitted_guard_alloc_meta(
    g: *mut CSiftUncommittedGuard,
    rel: *mut HostRel,
    out_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !g.is_null() {
            reserve_extents(&mut *g, 1)?;
        }
        let blk = alloc_meta_page_top_inner(rel)?;
        if !g.is_null() {
            let guard = &mut *g;
            *guard.ext.add(guard.next as usize) = CSiftExtent {
                start: blk,
                nblocks: 1,
            };
            guard.next += 1;
        }
        *out_blk = blk;
        Ok(())
    }
}
pub unsafe fn sift_rs_uncommitted_guard_track_extents(
    g: *mut CSiftUncommittedGuard,
    ext: *const CSiftExtent,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if g.is_null() || ext.is_null() || n <= 0 {
            return Ok(());
        }
        let guard = &mut *g;
        if !guard.armed {
            return Ok(());
        }
        guard.may_orphan = true;
        reserve_extents(guard, n)?;
        guard.may_orphan = false;
        sift_pg_base::guard::copy_opt(ext, guard.ext.add(guard.next as usize), n.max(0) as usize);
        guard.next += n;
        Ok(())
    }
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
pub unsafe fn sift_rs_uncommitted_guard_track_blocks(
    g: *mut CSiftUncommittedGuard,
    blks: *const u32,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let blk_slice = {
            if g.is_null() || blks.is_null() || n <= 0 || !(*g).armed {
                return Ok(());
            }
            sift_pg_base::guard::opt_slice(blks, n.max(0) as usize)
        };
        for &blk in blk_slice {
            if blk != INVALID_BLOCK_NUMBER {
                let e = CSiftExtent {
                    start: blk,
                    nblocks: 1,
                };
                sift_rs_uncommitted_guard_track_extents(g, &e, 1)?;
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_uncommitted_guard_track_part(
    g: *mut CSiftUncommittedGuard,
    d: *const u8,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        if g.is_null() || d.is_null() {
            return Ok(());
        }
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
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe fn sift_rs_uncommitted_guard_transfer(
    dst: *mut CSiftUncommittedGuard,
    src: *mut CSiftUncommittedGuard,
) -> Result<(), SiftError> {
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
            sift_pg_base::guard::copy_opt(
                s.ext,
                d.ext.add(d.next as usize),
                s.next.max(0) as usize,
            );
            d.next += s.next;
        }
        if s.nparts > 0 {
            sift_pg_base::guard::copy_opt(
                s.parts,
                d.parts.add(d.nparts as usize),
                s.nparts.max(0) as usize,
            );
            d.nparts += s.nparts;
        }
        d.may_orphan |= s.may_orphan;
        sift_uncommitted_guard_disarm(src);
    }
    Ok(())
}
pub unsafe extern "C" fn sift_uncommitted_guard_disarm(g: *mut CSiftUncommittedGuard) {
    if g.is_null() {
        return;
    }
    unsafe {
        let guard = &mut *g;
        guard.armed = false;
        guard.may_orphan = false;
        if !guard.ext.is_null() && !ptr::eq(guard.ext, guard.ext_inline.as_ptr()) {
            sift_r3_pfree(guard.ext);
        }
        if !guard.parts.is_null() && !ptr::eq(guard.parts, guard.part_inline.as_ptr()) {
            sift_r3_pfree(guard.parts);
        }
        guard.ext = ptr::null_mut();
        guard.parts = ptr::null_mut();
        guard.next = 0;
        guard.nparts = 0;
    }
}
pub unsafe extern "C" fn sift_uncommitted_guard_abort_quiet(g: *mut CSiftUncommittedGuard) {
    if g.is_null() {
        return;
    }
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
            let parts = sift_pg_base::guard::opt_slice(guard.parts, guard.nparts.max(0) as usize);
            for p in parts {
                let header_blk = desc_u32(&p.desc, SIFT_PART_DESC_HEADER_BLK_OFF);
                let part_gen = desc_u64(&p.desc, SIFT_PART_DESC_PART_GEN_OFF);
                sift_fsm_release_part_quiet(guard.rel, header_blk, part_gen, p.part_id);
            }
        }
        sift_uncommitted_guard_disarm(g);
    }
}
pub unsafe extern "C" fn sift_uncommitted_guard_finish(
    g: *mut CSiftUncommittedGuard,
    committed: bool,
) {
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
