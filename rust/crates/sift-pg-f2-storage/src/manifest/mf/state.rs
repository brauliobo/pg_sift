use crate::f2::manifest::edit::{Lock, PgBuf};
use crate::f2::manifest::fsm::rt_release::{
    alloc_meta_page_top, release_unpublished, release_unpublished_quiet, single_blocks,
};
use crate::f2::manifest::fsm::rt_struct::Retire;
use crate::f2::manifest::{sift_r3_pfree, try_alloc};
use crate::manifest::CSiftExtent;
use crate::manifest::mf::io::*;
use crate::manifest::pg_io::sift_f2_pg_page_expect_try;
use core::cell::Cell;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::batch::ManifestBatchState;
use sift_f2_manifest::owners_ops::OwnerEditSet;
use sift_f2_manifest::partlist_stream::ListPages;
use sift_f2_manifest::tree_tail::PartDirTreeState;
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftOwnerRoot, SiftPartitionEntry};
use sift_f2_wire::page::page_sum_ok;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{BlockNo, SiftError};
use sift_pg_base::pg::OnRelation as _;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::xact;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
/* ---- Pure-Rust internal state replacing C `BlkVec`, `Tree`, `Change` ---- */
#[derive(Default, Debug)]
pub(crate) struct MfCreated {
    pub blks: Vec<u32>,
    pub staged: *mut sift_abi::handles::SiftSpool,
    pub pending: u32,
}
impl MfCreated {
    pub fn new() -> Self {
        Self { blks: Vec::new(), staged: ptr::null_mut(), pending: 0 }
    }
    pub fn alloc_page(&mut self, rel: &HostRel) -> Result<u32, SiftError> {
        let blk = take_meta_page(rel)?;
        self.blks.push(blk);
        Ok(blk)
    }
    pub fn stage_block(&mut self, rel: &HostRel, preferred: bool) -> Result<u32, SiftError> {
        unsafe {
            let (p0, w0) = sift_mf_pg_usage();
            if self.staged.is_null() {
                let _ = sift_mf_pg_spool_op_try(0, &mut self.staged, ptr::null_mut(), 0)?;
            }
            let blk = if preferred { take_meta_page(rel)? } else { alloc_meta_page_top(rel)? };
            let (p1, w1) = sift_mf_pg_usage();
            sift_owner_stats.alloc_pages += p1.saturating_sub(p0);
            sift_owner_stats.alloc_wal += w1.saturating_sub(w0);
            self.pending = blk;
            let _ = sift_mf_pg_spool_op_try(1, &mut self.staged, (&raw const blk).cast_mut().cast(), size_of::<u32>())?;
            self.pending = 0;
            Ok(blk)
        }
    }
    pub fn commit_staged(&mut self) {
        if !self.staged.is_null() {
            let mut sp = self.staged;
            self.staged = ptr::null_mut();
            unsafe {
                let _ = sift_mf_pg_spool_op_try(4, &mut sp, ptr::null_mut(), 0);
            }
        }
    }
    pub fn discard_staged(&mut self, rel: &HostRel) {
        sift_mf_pg_phase_visit(4);
        if self.staged.is_null() || self.pending == INVALID_BLOCK_NUMBER {
            return;
        }
        if self.pending != 0 {
            release_unpublished_quiet(rel, &mut single_blocks(&[self.pending]));
        }
        if let Ok(mut left) = unsafe { sift_mf_pg_spool_op_try(2, &mut self.staged, ptr::null_mut(), 0) } {
            let mut blocks = [0u32; 64];
            while left > 0 {
                let bytes = (left as usize).min(size_of_val(&blocks));
                if unsafe { sift_mf_pg_spool_op_try(3, &mut self.staged, blocks.as_mut_ptr().cast(), bytes) }.is_err() {
                    break;
                }
                release_unpublished_quiet(rel, &mut single_blocks(&blocks[..bytes / size_of::<u32>()]));
                left -= bytes as u64;
            }
        }
        self.commit_staged();
    }
    pub fn free_created(&mut self, rel: &HostRel, quiet: bool) {
        if !self.blks.is_empty() {
            let mut left = single_blocks(&self.blks);
            if quiet {
                release_unpublished_quiet(rel, &mut left);
            } else {
                let _ = release_unpublished(rel, &mut left);
            }
            self.blks.truncate(left.len());
        }
        self.discard_staged(rel);
    }
    pub fn mark_published(&mut self) {
        self.blks.clear();
        self.pending = INVALID_BLOCK_NUMBER;
    }
}
pub(crate) fn take_meta_page(rel: &HostRel) -> Result<u32, SiftError> {
    match sift_mf_pg_take_preferred_page_try(rel)? {
        Some(blk) => Ok(blk),
        None => alloc_meta_page_top(rel),
    }
}
pub(crate) struct MfTree {
    pub meta: SiftColMetaPageData,
    pub state: PartDirTreeState,
}
pub(crate) struct MfChange<'a> {
    pub batch: Option<&'a ManifestBatchState>,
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
    pub retire: Option<Box<Retire>>,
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
    pub key_sig: u32,
    pub key_mixed: bool,
    pub key_cut: u64,
    pub key_lists: i32,
    pub key_least_gen: u64,
    pub committed: Option<&'a Cell<bool>>,
}
impl Default for MfChange<'_> {
    fn default() -> Self {
        Self {
            batch: None,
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
            key_sig: 0,
            key_mixed: false,
            key_cut: 0,
            key_lists: 0,
            key_least_gen: 0,
            committed: None,
        }
    }
}
impl MfChange<'_> {
    pub fn note_committed(&self) {
        if let Some(committed) = self.committed {
            committed.set(true);
        }
    }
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
pub fn rel_name_str(rel: &HostRel) -> String {
    rel.name()
}
#[inline]
pub const fn is_tail_backed(e: &SiftPartitionEntry) -> bool {
    (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0
}
#[inline]
pub const fn disk_tail_blk(e: &SiftPartitionEntry) -> u32 {
    if is_tail_backed(e) { e.pend_del_blk } else { INVALID_BLOCK_NUMBER }
}
#[inline]
pub fn encode_tail(e: &mut SiftPartitionEntry, tail_blk: u32) {
    e.flags |= SIFT_PARTENTRY_TAIL_BACKED;
    e.l0_slab_blk = INVALID_BLOCK_NUMBER;
    e.pend_del_blk = tail_blk;
}
#[inline]
pub fn entry_pack_count(e: &SiftPartitionEntry) -> u32 {
    let count = (e.flags & SIFT_PARTENTRY_PACK_MASK) >> SIFT_PARTENTRY_PACK_SHIFT;
    if count != 0 {
        count - 1
    } else {
        e.nparts.saturating_sub(u32::from(e.l0_count)).min(SIFT_PACKED_MIN_BATCH as u32)
    }
}
pub fn read_image_inner(
    rel: &HostRel,
    blk: u32,
    ptype: u16,
    magic: u32,
    generation: u64,
    part_id: u32,
    copy: &mut [u8; BLCKSZ],
) -> Result<(), SiftError> {
    unsafe {
        sift_mf_pg_phase_visit(1);
        copy.copy_from_slice(&**PgBuf::read(rel, blk, Lock::Share)?.page());
        sift_f2_pg_page_expect_try(rel.as_ptr(), copy.as_ptr(), blk, ptype, generation, part_id)?;
        let got_magic = u32::from_ne_bytes([
            copy[SIFT_PAGE_DATA_OFFSET],
            copy[SIFT_PAGE_DATA_OFFSET + 1],
            copy[SIFT_PAGE_DATA_OFFSET + 2],
            copy[SIFT_PAGE_DATA_OFFSET + 3],
        ]);
        if got_magic != magic || !page_sum_ok(&copy) {
            return Err(SiftError::corrupt_index(format!(
                "Block {blk}: the magic or the checksum of the manifest page is wrong."
            )));
        }
        Ok(())
    }
}
/// The pages of the part lists and of the part directory of an open relation.
pub(crate) struct RelListPages<'r>(pub(crate) &'r HostRel);

impl ListPages for RelListPages<'_> {
    fn read(
        &mut self,
        blk: BlockNo,
        kind: SiftPageType,
        magic: u32,
        generation: u64,
        part_id: u32,
        page: &mut [u8; BLCKSZ],
    ) -> Result<(), SiftError> {
        read_image_inner(self.0, blk.as_u32(), kind as u16, magic, generation, part_id, page)
    }

    fn named<T>(&self, found: Result<T, SiftError>) -> Result<T, SiftError> {
        found.on_relation(self.0)
    }
}
pub fn write_image_inner(rel: &HostRel, blk: u32, img: &[u8; BLCKSZ]) -> Result<(), SiftError> {
    unsafe { crate::storage::root::stor::sift_f2d_mf_write_image_try(rel, blk, img) }
}
pub fn write_pages_inner(rel: &HostRel, blks: &[u32], imgs: &[u8]) -> Result<(), SiftError> {
    let (pages, tail) = imgs.as_chunks::<BLCKSZ>();
    if !tail.is_empty() || pages.len() != blks.len() {
        return Err(SiftError::invariant("manifest page count does not match block count"));
    }
    match blks {
        [] => Ok(()),
        [blk] => write_image_inner(rel, *blk, &pages[0]),
        _ => crate::manifest::rt::bulk::write_page_images(rel, blks, pages),
    }
}
pub unsafe fn palloc_copy<T: Copy>(items: &[T], huge: bool) -> Result<*mut T, SiftError> {
    unsafe {
        let bytes = items.len().max(1) * size_of::<T>();
        let p: *mut T = try_alloc(McxtRef::from_raw(xact::current_context()), bytes, false, huge)?.cast();
        sift_pg_base::guard::write_slice(p, items.as_ref());
        Ok(p)
    }
}
#[derive(Debug)]
pub(crate) struct PublishGuard(pub CSiftManifestPublish);
impl PublishGuard {
    pub fn empty() -> Self {
        Self(CSiftManifestPublish::default())
    }
    pub fn acquire(&mut self, rel: &HostRel, excl: bool) -> Result<(), SiftError> {
        if self.0.lock.is_null() {
            unsafe { sift_mf_pg_publish_lock_try(rel, excl, &mut self.0) }?;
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
#[derive(Debug)]
pub(crate) struct ScratchMcxtGuard<'a> {
    _guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    pub cx: sift_pg_base::pg::PgMemCtx<'a>,
}
impl ScratchMcxtGuard<'_> {
    pub fn enter(name: &core::ffi::CStr) -> Result<Self, SiftError> {
        let mut scratch = Self::aside(name)?;
        scratch._guard = Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(scratch.cx.mcxt().as_ptr()) });
        Ok(scratch)
    }
    pub fn aside(name: &core::ffi::CStr) -> Result<Self, SiftError> {
        let cx = unsafe {
            let raw = sift_pg_base::pg::pg_try_call(|| {
                (crate::host::bindings().crt.sift_mem_allocset_create)(
                    sift_pg_base::pg::externs::CurrentMemoryContext,
                    name.as_ptr(),
                )
            })?;
            sift_pg_base::pg::PgMemCtx::from_owned(raw).ok_or_else(crate::manifest::oom_err)?
        };
        Ok(Self { _guard: None, cx })
    }
    pub fn reset(&self) {
        unsafe { crate::manifest::core_f2::MemoryContextReset(self.cx.mcxt().as_ptr()) };
    }
}
pub unsafe fn free_opt<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_r3_pfree(p) };
    }
}
