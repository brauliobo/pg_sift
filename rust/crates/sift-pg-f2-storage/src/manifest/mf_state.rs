//! Pure-Rust manifest builder/transaction state and RAII guards (split from `mf_io.rs`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::owners_ops::OwnerEditSet;
use sift_f2_manifest::tree_tail_ops::PartDirTreeState;
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftOwnerRoot, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use super::CSiftExtent;
use super::core_io_ops::sift_page_sum_ok;
use super::fsm_rt_release::{
    alloc_meta_page_top_inner, release_unpublished_inner, sift_fsm_release_unpublished_blocks_quiet,
};
use super::mf_io::*;
use super::pg_io::{
    BUFFER_LOCK_SHARE, CSiftRetire, PgBuf, sift_f2_pg_page_expect_try, sift_f2_pg_rel_name,
};
use crate::f2::manifest::{r3_alloc, r3_realloc, sift_r3_current_mcxt, sift_r3_pfree};
use crate::guard::host_try;

/* ---- Pure-Rust internal state replacing C `BlkVec`, `Tree`, `Change` ---- */

#[derive(Default, Debug)]
pub(crate) struct MfCreated {
    pub blks: Vec<u32>,
    pub staged: *mut c_void,
    pub pending: u32,
}

impl MfCreated {
    pub fn new() -> Self {
        Self {
            blks: Vec::new(),
            staged: ptr::null_mut(),
            pending: 0,
        }
    }

    pub fn alloc_page(&mut self, rel: *mut c_void) -> Result<u32, SiftError> {
        let mut blk = INVALID_BLOCK_NUMBER;
        let mut ok = false;
        host_try(|eb| unsafe { sift_mf_pg_take_preferred_page_try(rel, &mut blk, &mut ok, eb) })?;
        if !ok {
            blk = alloc_meta_page_top_inner(rel)?;
        }
        self.blks.push(blk);
        Ok(blk)
    }

    pub fn stage_block(&mut self, rel: *mut c_void, preferred: bool) -> Result<u32, SiftError> {
        let (mut p0, mut w0) = (0u64, 0u64);
        unsafe { sift_mf_pg_usage(&mut p0, &mut w0) };
        if self.staged.is_null() {
            host_try(|eb| unsafe {
                sift_mf_pg_spool_op_try(
                    0,
                    &mut self.staged,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    eb,
                )
            })?;
        }
        let mut blk = INVALID_BLOCK_NUMBER;
        let mut ok = false;
        if preferred {
            host_try(|eb| unsafe {
                sift_mf_pg_take_preferred_page_try(rel, &mut blk, &mut ok, eb)
            })?;
        }
        if !ok {
            blk = alloc_meta_page_top_inner(rel)?;
        }
        let (mut p1, mut w1) = (0u64, 0u64);
        unsafe {
            sift_mf_pg_usage(&mut p1, &mut w1);
            sift_owner_stats.alloc_pages += p1.saturating_sub(p0);
            sift_owner_stats.alloc_wal += w1.saturating_sub(w0);
        }
        self.pending = blk;
        host_try(|eb| unsafe {
            sift_mf_pg_spool_op_try(
                1,
                &mut self.staged,
                (&raw const blk).cast_mut().cast(),
                size_of::<u32>(),
                ptr::null_mut(),
                eb,
            )
        })?;
        self.pending = 0;
        Ok(blk)
    }

    pub fn commit_staged(&mut self) {
        if !self.staged.is_null() {
            let mut sp = self.staged;
            self.staged = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            unsafe {
                let _ = sift_mf_pg_spool_op_try(
                    4,
                    &mut sp,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut eb,
                );
            }
        }
    }

    pub fn discard_staged(&mut self, rel: *mut c_void) {
        unsafe { sift_mf_pg_phase_visit(4) };
        if self.staged.is_null() || self.pending == INVALID_BLOCK_NUMBER {
            return;
        }
        if self.pending != 0 {
            let mut n = 1i32;
            unsafe { sift_fsm_release_unpublished_blocks_quiet(rel, &self.pending, &mut n) };
        }
        let mut left = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_mf_pg_spool_op_try(2, &mut self.staged, ptr::null_mut(), 0, &mut left, &mut eb)
        };
        if st == SiftStatus::Ok {
            let mut blocks = [0u32; 64];
            let max_bytes = blocks.len() * size_of::<u32>();
            while left > 0 {
                let bytes = (left as usize).min(max_bytes);
                let mut n = (bytes / size_of::<u32>()) as c_int;
                let st2 = unsafe {
                    sift_mf_pg_spool_op_try(
                        3,
                        &mut self.staged,
                        blocks.as_mut_ptr().cast(),
                        bytes,
                        ptr::null_mut(),
                        &mut eb,
                    )
                };
                if st2 != SiftStatus::Ok {
                    break;
                }
                unsafe { sift_fsm_release_unpublished_blocks_quiet(rel, blocks.as_ptr(), &mut n) };
                left -= bytes as u64;
            }
        }
        self.commit_staged();
    }

    pub fn free_created(&mut self, rel: *mut c_void, quiet: bool) {
        if !self.blks.is_empty() {
            let mut n = self.blks.len() as c_int;
            if quiet {
                unsafe {
                    sift_fsm_release_unpublished_blocks_quiet(rel, self.blks.as_ptr(), &mut n)
                };
            } else {
                let _ = release_unpublished_inner(
                    rel,
                    true,
                    self.blks.as_ptr(),
                    ptr::null_mut(),
                    &mut n,
                );
            }
            self.blks.truncate(n.max(0) as usize);
        }
        self.discard_staged(rel);
    }

    pub fn mark_published(&mut self) {
        self.blks.clear();
        self.pending = INVALID_BLOCK_NUMBER;
    }
}

pub(crate) struct MfTree {
    pub meta: SiftColMetaPageData,
    pub state: PartDirTreeState,
}

pub(crate) struct MfChange {
    pub batch: *mut c_void,
    pub conflict: bool,
    pub first: usize,
    pub span: usize,
    pub leaves: Option<Vec<i32>>,
    pub offsets: Option<Vec<i32>>,
    pub ents: Vec<SiftPartitionEntry>,
    pub d_rows: i64,
    pub d_dead: i64,
    pub d_bytes: i64,
    pub d_partitions: i32,
    pub d_l0: i64,
    pub retire: Option<Box<CSiftRetire>>,
    pub owners: Option<OwnerEditSet>,
    pub old_owners: SiftOwnerRoot,
    pub new_owners: SiftOwnerRoot,
    pub old: Vec<u32>,
    pub struct_release: Vec<u32>,
    pub release: Vec<CSiftExtent>,
    pub set_scopes: bool,
    pub scope_dir_blk: u32,
    pub nscopes: u32,
    pub scope_dir_gen: u64,
    pub set_tier: bool,
    pub tier_has_v2: bool,
    pub tier_dir_blk: u32,
    pub ntier_parts: u32,
    pub tier_dir_gen: u64,
    pub set_cd_dir: bool,
    pub set_part_tail: bool,
    pub set_ptal_v2: bool,
    pub tail_bump_parts: Vec<u64>,
    pub new_min_xid: u64,
    pub key_sig: u32,
    pub key_mixed: bool,
    pub key_cut: u64,
    pub key_lists: i32,
    pub key_least_gen: u64,
    pub committed: *mut bool,
}

impl Default for MfChange {
    fn default() -> Self {
        Self {
            batch: ptr::null_mut(),
            conflict: false,
            first: 0,
            span: 0,
            leaves: None,
            offsets: None,
            ents: Vec::new(),
            d_rows: 0,
            d_dead: 0,
            d_bytes: 0,
            d_partitions: 0,
            d_l0: 0,
            retire: None,
            owners: None,
            old_owners: SiftOwnerRoot::default(),
            new_owners: SiftOwnerRoot::default(),
            old: Vec::new(),
            struct_release: Vec::new(),
            release: Vec::new(),
            set_scopes: false,
            scope_dir_blk: INVALID_BLOCK_NUMBER,
            nscopes: 0,
            scope_dir_gen: 0,
            set_tier: false,
            tier_has_v2: false,
            tier_dir_blk: INVALID_BLOCK_NUMBER,
            ntier_parts: 0,
            tier_dir_gen: 0,
            set_cd_dir: false,
            set_part_tail: false,
            set_ptal_v2: false,
            tail_bump_parts: Vec::new(),
            new_min_xid: 0,
            key_sig: 0,
            key_mixed: false,
            key_cut: 0,
            key_lists: 0,
            key_least_gen: 0,
            committed: ptr::null_mut(),
        }
    }
}

impl MfChange {
    pub fn note_tail_bump(&mut self, part_id: u64) {
        if !self.tail_bump_parts.contains(&part_id) {
            self.tail_bump_parts.push(part_id);
        }
    }

    pub fn note_key_sig(&mut self, sig: u32) {
        if sig == 0 {
            return;
        }
        if self.key_sig != 0 && sig != self.key_sig {
            self.key_mixed = true;
        }
        self.key_sig = sig;
    }

    pub fn note_list(&mut self, least_gen: u64) {
        if self.key_lists == 0 {
            self.key_least_gen = least_gen;
        } else {
            self.key_least_gen = self.key_least_gen.min(least_gen);
        }
        self.key_lists += 1;
    }

    pub fn account(&mut self, before: &SiftPartitionEntry, after: &SiftPartitionEntry) {
        self.d_rows += (after.total_rows as i64).wrapping_sub(before.total_rows as i64);
        self.d_dead += (after.total_dead as i64).wrapping_sub(before.total_dead as i64);
        self.d_bytes += (after.total_bytes as i64).wrapping_sub(before.total_bytes as i64);
        self.d_l0 += i64::from(after.l0_count) - i64::from(before.l0_count);
    }

    pub fn ensure_owners(&mut self) -> &mut OwnerEditSet {
        self.owners.get_or_insert_with(OwnerEditSet::new)
    }
}

/* ---- Helpers ---- */

#[inline]
pub fn rel_name_str(rel: *mut c_void) -> String {
    if rel.is_null() {
        return String::new();
    }
    let p = unsafe { sift_f2_pg_rel_name(rel) };
    if p.is_null() {
        return String::new();
    }
    unsafe { core::ffi::CStr::from_ptr(p) }
        .to_string_lossy()
        .into_owned()
}

#[inline]
pub const fn is_tail_backed(e: &SiftPartitionEntry) -> bool {
    (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0
}

#[inline]
pub const fn disk_tail_blk(e: &SiftPartitionEntry) -> u32 {
    if is_tail_backed(e) {
        e.pend_del_blk
    } else {
        INVALID_BLOCK_NUMBER
    }
}

#[inline]
pub fn encode_tail(e: &mut SiftPartitionEntry, tail_blk: u32) {
    e.flags |= SIFT_PARTENTRY_TAIL_BACKED;
    e.l0_slab_blk = INVALID_BLOCK_NUMBER;
    e.pend_del_blk = tail_blk;
}

#[inline]
pub fn older_active(a: u64, xid: u64) -> u64 {
    if xid >= 3 && (a == 0 || xid < a) {
        xid
    } else {
        a
    }
}

#[inline]
pub fn entry_pack_count(e: &SiftPartitionEntry) -> u32 {
    let count = (e.flags & SIFT_PARTENTRY_PACK_MASK) >> SIFT_PARTENTRY_PACK_SHIFT;
    if count != 0 {
        count - 1
    } else {
        e.nparts
            .saturating_sub(u32::from(e.l0_count))
            .min(SIFT_PACKED_MIN_BATCH as u32)
    }
}

pub fn read_image_inner(
    rel: *mut c_void,
    blk: u32,
    ptype: u16,
    magic: u32,
    generation: u64,
    part_id: u32,
    copy: &mut [u8; BLCKSZ],
) -> Result<(), SiftError> {
    unsafe { sift_mf_pg_phase_visit(1) };
    {
        let buf = PgBuf::read(rel, blk, BUFFER_LOCK_SHARE)?;
        unsafe { ptr::copy_nonoverlapping(buf.page, copy.as_mut_ptr(), BLCKSZ) };
    }
    host_try(|eb| unsafe {
        sift_f2_pg_page_expect_try(rel, copy.as_ptr(), blk, ptype, generation, part_id, eb)
    })?;
    let got_magic = u32::from_ne_bytes([
        copy[SIFT_PAGE_DATA_OFFSET],
        copy[SIFT_PAGE_DATA_OFFSET + 1],
        copy[SIFT_PAGE_DATA_OFFSET + 2],
        copy[SIFT_PAGE_DATA_OFFSET + 3],
    ]);
    if got_magic != magic || !unsafe { sift_page_sum_ok(copy.as_ptr()) } {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk}: the magic or the checksum of the manifest page is wrong."),
            detail: String::new(),
        });
    }
    Ok(())
}

pub fn write_image_inner(rel: *mut c_void, blk: u32, img: &[u8; BLCKSZ]) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_mf_pg_write_image_try(rel, blk, img.as_ptr(), eb) })
}

pub fn write_pages_inner(rel: *mut c_void, blks: &[u32], imgs: &[u8]) -> Result<(), SiftError> {
    if blks.is_empty() {
        return Ok(());
    }
    host_try(|eb| unsafe {
        sift_mf_pg_write_pages_try(rel, blks.as_ptr(), imgs.as_ptr(), blks.len() as c_int, eb)
    })
}

pub unsafe fn palloc_copy<T: Copy>(items: &[T], huge: bool) -> Result<*mut T, SiftError> {
    let bytes = items.len().max(1) * size_of::<T>();
    let p: *mut T = unsafe { r3_alloc(sift_r3_current_mcxt(), bytes, false, huge)?.cast() };
    if !items.is_empty() {
        unsafe { ptr::copy_nonoverlapping(items.as_ptr(), p, items.len()) };
    }
    Ok(p)
}

/// Direct C-ABI export replacing `sift_mf_blk_add` (used by `src/col/f2/f2d_root_pg.c`).
///
/// # Safety
/// `b` must be a valid writable `BlkVec`.
pub(crate) unsafe fn sift_mf_blk_add(b: *mut CBlkVec, blk: u32) {
    super::pg_io::pg_call_res(ptr::null_mut(), || {
        let v = unsafe { &mut *b };
        if v.n == v.max {
            let nmax = (v.max * 2).max(16);
            let bytes = (nmax as usize) * size_of::<u32>();
            let p: *mut u32 = if v.v.is_null() {
                unsafe { r3_alloc(sift_r3_current_mcxt(), bytes, false, false)?.cast() }
            } else {
                unsafe { r3_realloc(v.v.cast(), bytes, false)?.cast() }
            };
            v.v = p;
            v.max = nmax;
        }
        unsafe { *v.v.add(v.n as usize) = blk };
        v.n += 1;
        Ok(())
    });
}

/// RAII guard for `SiftManifestPublish` lock.
#[derive(Debug)]
pub(crate) struct PublishGuard(pub CSiftManifestPublish);
impl PublishGuard {
    pub fn empty() -> Self {
        Self(CSiftManifestPublish::default())
    }
    pub fn acquire(&mut self, rel: *mut c_void, excl: bool) -> Result<(), SiftError> {
        if self.0.lock.is_null() {
            host_try(|eb| unsafe { sift_mf_pg_publish_lock_try(rel, excl, &mut self.0, eb) })?;
        }
        Ok(())
    }
    pub fn unlock(&mut self) {
        if !self.0.lock.is_null() {
            let p = self.0;
            self.0 = CSiftManifestPublish::default();
            unsafe { sift_manifest_publish_unlock(p) };
        }
    }
}
impl Drop for PublishGuard {
    fn drop(&mut self) {
        self.unlock();
    }
}

/// RAII guard for a scratch PG `MemoryContext`.
#[derive(Debug)]
pub(crate) struct ScratchMcxtGuard {
    pub old: *mut HostMemCtx,
    pub cx: *mut HostMemCtx,
}
impl ScratchMcxtGuard {
    pub fn enter(name: &core::ffi::CStr) -> Result<Self, SiftError> {
        let mut old = ptr::null_mut();
        let mut cx = ptr::null_mut();
        host_try(|eb| unsafe { sift_mf_pg_mcxt_enter_try(name.as_ptr(), &mut old, &mut cx, eb) })?;
        Ok(Self { old, cx })
    }
    /// A scratch context the caller stays out of, for leaves that open in `cx`, copy out, then reset it.
    pub fn aside(name: &core::ffi::CStr) -> Result<Self, SiftError> {
        let scratch = Self::enter(name)?;
        unsafe { super::mf_io::sift_mf_pg_mcxt_switch(scratch.old) };
        Ok(scratch)
    }
    pub fn reset(&self) {
        unsafe { sift_mf_pg_mcxt_reset(self.cx) };
    }
}
impl Drop for ScratchMcxtGuard {
    fn drop(&mut self) {
        unsafe { sift_mf_pg_mcxt_leave(self.old, self.cx) };
    }
}

pub unsafe fn free_opt<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_r3_pfree(p.cast()) };
    }
}

#[inline]
pub unsafe fn owner_root_ref(page: *const u8) -> &'static SiftOwnerRoot {
    unsafe {
        &*page
            .add(SIFT_PAGE_DATA_OFFSET + size_of::<SiftColMetaPageData>())
            .cast::<SiftOwnerRoot>()
    }
}

#[inline]
pub unsafe fn owner_root_mut<'a>(page: *mut u8) -> &'a mut SiftOwnerRoot {
    unsafe {
        &mut *page
            .add(SIFT_PAGE_DATA_OFFSET + size_of::<SiftColMetaPageData>())
            .cast::<SiftOwnerRoot>()
    }
}

pub const INVALID_BUF: i32 = INVALID_BUFFER;
