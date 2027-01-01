use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::fsm::core::release_guard_check_batch;
use crate::f2::manifest::fsm::rt_release::{alloc_meta_page_top, release_unpublished_quiet, single_blocks};
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::fsm::tree::{check_unheld, release_quiet};
use crate::f2::manifest::page::Page;
use crate::manifest::fm::{release_part_quiet, sift_r3_fsm_testing_assert_enabled};
use crate::manifest::{INVALID_BLOCK_NUMBER, sift_r3_pfree, try_alloc, try_realloc};
use crate::storage::abi::SiftPartDesc;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_fsm::coalesce::ReleaseCheck;
use sift_host::SiftError;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::xact;
use sift_pg_base::pg::xact::hold_interrupts;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
use sift_pg_base::zero::FromZeros;
/// Refuses extents that overlap each other. With assertions on, also those that the space map already holds.
pub(crate) fn release_guard(rel: &HostRel, root: &Page, extents: &[CSiftExtent]) -> Result<(), SiftError> {
    let releasing = release_guard_check_batch(extents)?;
    if releasing.is_empty() || !sift_r3_fsm_testing_assert_enabled() {
        return Ok(());
    }
    check_unheld(rel, root, &ReleaseCheck::new(releasing)?)
}
pub fn sift_fsm_release_quiet(rel: Option<&HostRel>, extents: &[CSiftExtent], safexid: u64) {
    if let (Some(rel), [_, ..]) = (rel, extents) {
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
/// Up to `N` values in place, more of them in the memory context of the guard. A null `heap` means in place, so a
/// guard can move.
#[repr(C)]
#[derive(Debug)]
struct GuardEntries<T, const N: usize> {
    heap: *mut T,
    len: c_int,
    cap: c_int,
    inline: [T; N],
}
impl<T: Copy, const N: usize> GuardEntries<T, N> {
    fn as_mut_slice(&mut self) -> &mut [T] {
        let len = self.len as usize;
        if self.heap.is_null() {
            &mut self.inline[..len]
        } else {
            unsafe { sift_pg_base::guard::opt_slice_mut(self.heap, len) }
        }
    }
    /// # Safety
    /// `cx` lives until `clear`.
    unsafe fn reserve(&mut self, cx: McxtRef<'_>, more: usize) -> Result<(), SiftError> {
        let used = self.len as usize;
        let cap = if self.heap.is_null() { N } else { self.cap as usize };
        if used + more <= cap {
            return Ok(());
        }
        let grown = (cap * 2).max(used + more);

        // SAFETY: the storage in use holds `used` values, and the new one is larger.
        unsafe {
            self.heap = if self.heap.is_null() {
                let heap = try_alloc::<T>(cx, grown, false)?.into_raw().cast();
                copy_opt(self.inline.as_ptr(), heap, used);
                heap
            } else {
                try_realloc::<T>(sift_pg_base::guard::opt_slice_mut(self.heap.cast(), cap), grown, false)?
                    .into_raw()
                    .cast()
            };
        }
        self.cap = grown as c_int;
        Ok(())
    }
    /// # Safety
    /// As for `reserve`.
    unsafe fn extend(&mut self, cx: McxtRef<'_>, values: &[T]) -> Result<(), SiftError> {
        // SAFETY: `reserve` makes room for the values.
        unsafe {
            self.reserve(cx, values.len())?;
            let start = self.len as usize;
            if self.heap.is_null() {
                self.inline[start..start + values.len()].copy_from_slice(values);
            } else {
                copy_opt(values.as_ptr(), self.heap.add(start), values.len());
            }
        }
        self.len += values.len() as c_int;
        Ok(())
    }
    fn clear(&mut self) {
        if !self.heap.is_null() {
            // SAFETY: `reserve` allocated it, and nothing keeps it after this.
            unsafe { sift_r3_pfree(self.heap) };
        }
        (self.heap, self.len) = (ptr::null_mut(), 0);
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct UncommittedPart {
    header_blk: u32,
    part_id: u32,
    part_gen: u64,
}
sift_pg_base::from_zeros!(UncommittedPart);
/// The blocks and parts a write made before a manifest names them. They go back to the allocator when it fails.
///
/// A guard of zeros tracks nothing.
#[repr(C)]
#[derive(Debug)]
pub struct UncommittedGuard {
    rel: *mut HostRel,
    cx: *mut HostMemCtx,
    ext: GuardEntries<CSiftExtent, 8>,
    parts: GuardEntries<UncommittedPart, 4>,
    armed: bool,
    may_orphan: bool,
}
const _: () = assert!(size_of::<UncommittedGuard>() == 184);
sift_pg_base::from_zeros!(UncommittedGuard);
pub(crate) fn allocate_meta(rel: &HostRel, guard: Option<&mut UncommittedGuard>) -> Result<u32, SiftError> {
    match guard {
        Some(g) => g.alloc_meta(rel),
        None => alloc_meta_page_top(rel),
    }
}
impl UncommittedGuard {
    /// # Safety
    /// `rel` stays open, and the current memory context lives, until `disarm`, `abort` or `finish`.
    pub unsafe fn new(rel: &HostRel) -> Self {
        Self { rel: rel.as_ptr(), armed: true, ..Self::unarmed() }
    }
    /// A guard for a write whose blocks another guard tracks. It knows the current memory context.
    pub fn unarmed() -> Self {
        // SAFETY: a backend always has a current memory context.
        Self { cx: xact::current_context(), ..FromZeros::new_zeroed() }
    }
    pub const fn is_armed(&self) -> bool {
        self.armed
    }
    pub fn context(&self) -> McxtRef<'_> {
        unsafe { McxtRef::from_raw(self.cx) }
    }
    pub fn relation(&self) -> Option<&HostRel> {
        unsafe { self.rel.as_ref() }
    }
    pub const fn part_count(&self) -> c_int {
        self.parts.len
    }
    pub fn alloc_meta(&mut self, rel: &HostRel) -> Result<u32, SiftError> {
        if !self.armed {
            return alloc_meta_page_top(rel);
        }
        // SAFETY: `new` requires a context that outlives the guard.
        unsafe { self.ext.reserve(McxtRef::from_raw(self.cx), 1) }?;
        let start = alloc_meta_page_top(rel)?;
        self.keep_extents(&[CSiftExtent { start, nblocks: 1 }])?;
        Ok(start)
    }
    fn keep_extents(&mut self, extents: &[CSiftExtent]) -> Result<(), SiftError> {
        // SAFETY: as in `alloc_meta`.
        unsafe { self.ext.extend(McxtRef::from_raw(self.cx), extents) }
    }
    pub fn track_extents(&mut self, extents: &[CSiftExtent]) -> Result<(), SiftError> {
        if self.armed && !extents.is_empty() {
            self.may_orphan = true;
            self.keep_extents(extents)?;
            self.may_orphan = false;
        }
        Ok(())
    }
    pub fn track_blocks(&mut self, blocks: &[u32]) -> Result<(), SiftError> {
        let mut used = blocks.iter().filter(|&&blk| blk != INVALID_BLOCK_NUMBER);
        used.try_for_each(|&start| self.track_extents(&[CSiftExtent { start, nblocks: 1 }]))
    }
    pub fn track_part(&mut self, part: &SiftPartDesc, part_id: u32) -> Result<(), SiftError> {
        if self.armed && part.header_blk != INVALID_BLOCK_NUMBER && part.ext_flags & SIFT_PART_EXT_REMOTE == 0 {
            self.may_orphan = true;
            let part = UncommittedPart { header_blk: part.header_blk, part_id, part_gen: part.part_gen };
            // SAFETY: as in `alloc_meta`.
            unsafe { self.parts.extend(McxtRef::from_raw(self.cx), &[part]) }?;
            self.may_orphan = false;
        }
        Ok(())
    }
    /// Takes over what `from` tracks.
    pub fn absorb(&mut self, from: &mut Self) -> Result<(), SiftError> {
        if from.armed && self.armed {
            // SAFETY: as in `alloc_meta`. Both lists have room before one of them grows.
            unsafe {
                self.ext.reserve(McxtRef::from_raw(self.cx), from.ext.len as usize)?;
                self.parts.reserve(McxtRef::from_raw(self.cx), from.parts.len as usize)?;
                self.ext.extend(McxtRef::from_raw(self.cx), from.ext.as_mut_slice())?;
                self.parts.extend(McxtRef::from_raw(self.cx), from.parts.as_mut_slice())?;
            }
            self.may_orphan |= from.may_orphan;
        }
        from.disarm();
        Ok(())
    }
    /// The manifest names everything the guard tracks.
    pub fn disarm(&mut self) {
        (self.armed, self.may_orphan) = (false, false);
        self.ext.clear();
        self.parts.clear();
    }
    /// Gives back what the guard tracks. What cannot be released is left to the sweep of orphans.
    pub fn abort(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        // SAFETY: `new` requires an open relation and a live context.
        unsafe {
            let _cx = PgMcxtGuard::switch(self.cx);
            if let Some(rel) = self.rel.as_ref() {
                if self.may_orphan {
                    note_orphans(rel);
                }
                release_unpublished_quiet(rel, &mut self.ext.as_mut_slice().to_vec());
                for part in self.parts.as_mut_slice() {
                    sift_fsm_release_part_quiet(Some(rel), part.header_blk, part.part_gen, part.part_id);
                }
            }
        }
        self.disarm();
    }
    pub fn finish(&mut self, committed: bool) {
        let _held = hold_interrupts();
        if committed {
            self.disarm();
        } else {
            self.abort();
        }
    }
}
pub unsafe extern "C" fn sift_uncommitted_guard_init(g: *mut UncommittedGuard, rel: *mut HostRel) {
    // SAFETY: C passes room for a guard, and keeps to `new`.
    unsafe { g.write(UncommittedGuard::new(&*rel)) };
}
pub extern "C" fn sift_uncommitted_guard_disarm(g: &mut UncommittedGuard) {
    g.disarm();
}
pub extern "C" fn sift_uncommitted_guard_abort_quiet(g: &mut UncommittedGuard) {
    g.abort();
}
pub extern "C" fn sift_uncommitted_guard_finish(g: &mut UncommittedGuard, committed: bool) {
    g.finish(committed);
}
