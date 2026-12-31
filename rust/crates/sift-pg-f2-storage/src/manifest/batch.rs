//! The new part list of one partition, written page by page before it takes the place of the stored one.

use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;

use sift_abi::HostRel;
use sift_abi::handles::SiftManifestBatch;
use sift_f2_manifest::batch::ManifestBatchState;
use sift_f2_manifest::partdir::leaf_search;
use sift_f2_manifest::partlist_stream::collect_partlist_blocks_with;
use sift_f2_manifest::wire::{
    SIFT_PARTLIST_CAP, SiftColDeltaAnchor, SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::{BLCKSZ, SiftPageType};
use sift_host::{BlockNo, SiftError};

use super::CSiftExtent;
use crate::guard::opt_slice;
use crate::manifest::fsm::rt_release::{release_unpublished_quiet, single_blocks};
use crate::manifest::mf::io::{
    CSiftManifestEdit, MfChange, MfCreated, MfTree, SIFT_PARTENTRY_HAS_COL_DELTA, is_tail_backed, read_image_inner,
    sift_mf_pg_dv_stream_len_try, sift_mf_pg_gate_try, sift_mf_pg_phase_visit, sift_mf_pg_rs_own_try,
    sift_mf_pg_rs_owned_drop, sift_owner_stats, take_meta_page, write_image_inner,
};
use crate::manifest::mf::rt_parts::{new_gen_inner, read_col_delta_inner};
use crate::manifest::mf::rt_write::{build_scopes_inner, find_leaf, read_leaves, run_change_inner};
use crate::manifest::pg_io::{pg_call_res, rel_nblocks, sift_f2_pg_log};

#[derive(Debug)]
pub struct ManifestBatch<'rel> {
    rel: &'rel HostRel,
    state: ManifestBatchState,
    committed: Cell<bool>,
}

impl<'rel> ManifestBatch<'rel> {
    pub fn begin(
        rel: &'rel HostRel,
        before: &SiftPartitionEntry,
        version: u64,
        key_sig: u32,
    ) -> Result<Self, SiftError> {
        let anchor =
            if is_tail_backed(before) { SiftColDeltaAnchor::none() } else { read_col_delta_inner(rel, before)? };
        sift_mf_pg_phase_visit(8);
        let state = ManifestBatchState::begin(*before, version, key_sig, new_gen_inner(rel, 1)?, anchor);
        Ok(Self { rel, state, committed: Cell::new(false) })
    }

    fn alloc_page(&mut self) -> Result<u32, SiftError> {
        let blk = take_meta_page(self.rel)?;
        self.state.created.push(blk);
        Ok(blk)
    }

    fn flush_page(&mut self, last: bool) -> Result<(), SiftError> {
        let is_first = self.state.current == BlockNo::INVALID.as_u32();
        let first = if is_first { Some(self.alloc_page()?) } else { None };
        let next = if last { BlockNo::INVALID.as_u32() } else { self.alloc_page()? };
        let (blk, image) = self.state.format_flush_page(first, next)?;
        write_image_inner(self.rel, blk, &image)
    }

    pub fn put(&mut self, part: &SiftPartDesc) -> Result<(), SiftError> {
        if self.state.page_buf.len() >= SIFT_PARTLIST_CAP {
            self.flush_page(false)?;
        }
        self.state.push_part(*part)
    }

    fn retire(&mut self, extents: impl IntoIterator<Item = CSiftExtent>) {
        self.state.retired.extend(extents.into_iter().map(|e| (e.start, e.nblocks)));
    }

    /// Puts the list in its place. Returns false when the partition changed meanwhile.
    pub fn publish(&mut self) -> Result<bool, SiftError> {
        let (rel, before) = (self.rel, self.state.before);
        if !self.state.page_buf.is_empty() {
            self.flush_page(true)?;
        } else if (before.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            return Ok(false);
        }
        sift_mf_pg_phase_visit(10);
        let mut read = |blk: BlockNo, kind: SiftPageType, magic: u32, g: u64, part: u32, page: &mut [u8; BLCKSZ]| {
            read_image_inner(rel, blk.as_u32(), kind as u16, magic, g, part, page)
        };
        let (blocks, descriptors) = collect_partlist_blocks_with(&before, rel_nblocks(rel)? as usize, &mut read)?;
        // SAFETY: only this process uses its counters.
        unsafe {
            sift_owner_stats.list_pages += blocks.len() as u64;
            sift_owner_stats.descriptors += descriptors;
        }
        self.retire(blocks.iter().map(|blk| CSiftExtent { start: blk.as_u32(), nblocks: 1 }));
        sift_mf_pg_gate_try(0)?;
        let this = &*self;
        run_change_inner(rel, &[before.part_id], Some(&before.key_lo), false, |rel, t, ch, created| {
            this.apply(rel, t, ch, created)
        })?;
        let text = format!(
            "sift vacuum publication: retired={} written={} vectors={} committed={}",
            blocks.len(),
            self.state.created.len(),
            self.state.vectors.len(),
            i32::from(self.committed.get())
        );
        if let Ok(text) = std::ffi::CString::new(text) {
            sift_f2_pg_log(0, &text);
        }
        Ok(self.committed.get())
    }

    fn apply<'c>(
        &'c self,
        rel: &HostRel,
        t: &mut MfTree,
        ch: &mut MfChange<'c>,
        created: &mut MfCreated,
    ) -> Result<(), SiftError> {
        let state = &self.state;
        read_leaves(t, find_leaf(t, &state.before.key_lo), 1, ch)?;
        let idx = leaf_search(&ch.ents, &state.before.key_lo);
        sift_mf_pg_phase_visit(9);
        ch.conflict = !ch.ents.get(idx).is_some_and(|now| state.entry_still_current(now, t.meta.manifest_version));
        for &(blk, len) in &state.vectors {
            if ch.conflict {
                break;
            }
            ch.conflict = sift_mf_pg_dv_stream_len_try(rel, blk)? != len;
        }
        if ch.conflict {
            return Ok(());
        }
        let mut after = state.after;
        after.refresh_hot_active();
        ch.ents[idx] = after;
        ch.committed = Some(&self.committed);
        ch.batch = Some(state);
        if let Some(scope) = &state.scope_ref {
            let edit = CSiftManifestEdit { update_scopes: scope, nupdate_scopes: 1, ..CSiftManifestEdit::default() };
            build_scopes_inner(rel, t, ch, &edit, created)?;
        }
        ch.note_key_sig(state.key_sig);
        ch.note_list(state.least);
        ch.account(&state.before, &after);
        Ok(())
    }

    /// Gives the pages back when the list did not take its place.
    pub fn give_back(&self) {
        sift_mf_pg_phase_visit(11);
        if !self.committed.get() {
            release_unpublished_quiet(self.rel, &mut single_blocks(&self.state.created));
        }
    }
}

/// A batch that a memory context owns, so that an error of the server frees it.
#[derive(Debug)]
pub struct ManifestBatchHandle {
    batch: ManifestBatch<'static>,
    owned: *mut c_void,
}

unsafe extern "C" fn drop_handle(handle: *mut c_void) {
    // SAFETY: the context calls it once, with the box that `sift_manifest_batch_begin` gave it.
    unsafe { sift_pg_base::guard::drop_raw_box(handle.cast::<ManifestBatchHandle>()) };
}

/// # Safety
/// `batch` comes from [`sift_manifest_batch_begin`], has not ended, and nothing else uses it meanwhile.
unsafe fn batch_of<'a>(batch: *mut SiftManifestBatch) -> &'a mut ManifestBatch<'static> {
    // SAFETY: the caller promises it.
    unsafe { &mut (*batch.cast::<ManifestBatchHandle>()).batch }
}

pub fn batch_committed(handle: Option<&ManifestBatchHandle>) -> bool {
    handle.is_some_and(|handle| handle.batch.committed.get())
}

/// # Safety
/// `rel` stays open until the batch ends, and `before` points to an entry.
pub unsafe extern "C" fn sift_manifest_batch_begin(
    rel: *mut HostRel,
    before: *const SiftPartitionEntry,
    version: u64,
    key_sig: u32,
) -> *mut c_void {
    pg_call_res(rel, || {
        // SAFETY: the caller promises it.
        let batch = unsafe { ManifestBatch::begin(&*rel, &*before, version, key_sig) }?;
        let handle: *mut c_void = Box::into_raw(Box::new(ManifestBatchHandle { batch, owned: ptr::null_mut() })).cast();
        // SAFETY: the box is ours until the context has it, and stays where it is after that.
        unsafe {
            sift_mf_pg_rs_own_try(handle, drop_handle, &mut (*handle.cast::<ManifestBatchHandle>()).owned)
                .inspect_err(|_| drop_handle(handle))?;
        }
        Ok(handle)
    })
}

/// # Safety
/// As for [`batch_of`]; `input` points to a part.
pub unsafe fn sift_manifest_batch_expect(batch: *mut SiftManifestBatch, input: *const SiftPartDesc, dv_len: u32) {
    // SAFETY: the caller promises it.
    unsafe { batch_of(batch).state.expect_input(&*input, dv_len) };
}

/// # Safety
/// As for [`batch_of`]; `ext` points to `n` runs.
pub unsafe fn sift_manifest_batch_retire(batch: *mut SiftManifestBatch, ext: *const CSiftExtent, n: i32) {
    // SAFETY: the caller promises it.
    unsafe { batch_of(batch).retire(opt_slice(ext, n.max(0) as usize).iter().copied()) };
}

/// # Safety
/// As for [`batch_of`]; `scope` points to a reference.
pub(crate) unsafe fn sift_manifest_batch_set_scope_ref(
    batch: *mut SiftManifestBatch,
    scope: *const SiftManifestScopeRef,
) {
    // SAFETY: the caller promises it.
    unsafe { batch_of(batch).state.scope_ref = Some(*scope) };
}

/// # Safety
/// As for [`batch_of`]; `part` points to a part.
pub unsafe fn sift_manifest_batch_put(batch: *mut SiftManifestBatch, part: *const SiftPartDesc) {
    // SAFETY: the caller promises it.
    let (batch, part) = unsafe { (batch_of(batch), &*part) };
    pg_call_res(ptr::from_ref(batch.rel).cast_mut(), || batch.put(part));
}

/// # Safety
/// As for [`batch_of`].
pub unsafe fn sift_manifest_batch_publish(batch: *mut SiftManifestBatch) -> bool {
    // SAFETY: the caller promises it.
    let batch = unsafe { batch_of(batch) };
    pg_call_res(ptr::from_ref(batch.rel).cast_mut(), || batch.publish())
}

/// # Safety
/// As for [`batch_of`]; the batch is gone after this.
pub unsafe extern "C" fn sift_manifest_batch_end(batch: *mut SiftManifestBatch) {
    // SAFETY: the caller promises it.
    unsafe {
        let handle = &*batch.cast::<ManifestBatchHandle>();
        handle.batch.give_back();
        sift_mf_pg_rs_owned_drop(handle.owned);
    }
}
