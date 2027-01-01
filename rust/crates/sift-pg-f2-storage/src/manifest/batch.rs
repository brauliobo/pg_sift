//! The new part list of one partition, written page by page before it takes the place of the stored one.

use crate::manifest::mf::state::RelListPages;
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
use sift_host::{BlockNo, SiftError};

use super::CSiftExtent;

use crate::manifest::fsm::rt_release::{release_unpublished_quiet, single_blocks};
use crate::manifest::mf::io::{
    CSiftManifestEdit, MfChange, MfCreated, MfTree, SIFT_PARTENTRY_HAS_COL_DELTA, is_tail_backed,
    sift_mf_pg_dv_stream_len_try, sift_mf_pg_gate_try, sift_mf_pg_phase_visit, sift_owner_stats, take_meta_page,
    write_image_inner,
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
        let (blocks, descriptors) =
            collect_partlist_blocks_with(&before, rel_nblocks(rel)? as usize, &mut RelListPages(rel))?;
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
    pg_call_res(unsafe { rel.as_ref() }, || {
        // SAFETY: the caller promises it.
        let batch = unsafe { ManifestBatch::begin(&*rel, &*before, version, key_sig) }?;
        let handle: *mut c_void = Box::into_raw(Box::new(ManifestBatchHandle { batch, owned: ptr::null_mut() })).cast();
        // SAFETY: the box is ours until the context has it, and stays where it is after that.
        unsafe {
            (*handle.cast::<ManifestBatchHandle>()).owned = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::server::sift_rs_own(
                    sift_pg_base::pg::externs::CurrentMemoryContext,
                    handle,
                    drop_handle,
                )
            })
            .inspect_err(|_| drop_handle(handle))?;
        }
        Ok(handle)
    })
}

pub fn sift_manifest_batch_expect(handle: &mut ManifestBatchHandle, input: &SiftPartDesc, dv_len: u32) {
    handle.batch.state.expect_input(input, dv_len);
}
pub fn sift_manifest_batch_retire(handle: &mut ManifestBatchHandle, ext: &[CSiftExtent]) {
    handle.batch.retire(ext.iter().copied());
}
pub(crate) fn sift_manifest_batch_set_scope_ref(handle: &mut ManifestBatchHandle, scope: &SiftManifestScopeRef) {
    handle.batch.state.scope_ref = Some(*scope);
}
pub fn sift_manifest_batch_put(handle: &mut ManifestBatchHandle, part: &SiftPartDesc) {
    let batch = &mut handle.batch;
    pg_call_res(Some(batch.rel), || batch.put(part));
}
pub fn sift_manifest_batch_publish(handle: &mut ManifestBatchHandle) -> bool {
    let batch = &mut handle.batch;
    pg_call_res(Some(batch.rel), || batch.publish())
}

/// # Safety
/// The handle belongs to a live batch and will never be used again.
pub unsafe extern "C" fn sift_manifest_batch_end(batch: *mut SiftManifestBatch) {
    // SAFETY: the caller promises it.
    unsafe {
        let handle = &*batch.cast::<ManifestBatchHandle>();
        handle.batch.give_back();
        crate::manifest::core_f2::sift_rs_owned_drop(handle.owned.cast());
    }
}
