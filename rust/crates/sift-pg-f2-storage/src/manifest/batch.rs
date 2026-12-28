use super::CSiftExtent;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::manifest::fsm::rt_release::alloc_meta_page_top_inner;
use crate::manifest::mf::io::{sift_mf_pg_take_preferred_page_try, write_image_inner};
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftManifestBatch;
use sift_f2_manifest::batch::ManifestBatchState;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry,
};
use sift_host::{BlockNo, SiftError};
#[allow(missing_debug_implementations)]
pub struct ManifestBatchHandle {
    state: ManifestBatchState,
    rel: *mut sift_abi::HostRel,
    pending: u32,
    committed: *mut bool,
    owned: *mut c_void,
}
impl ManifestBatchHandle {
    fn alloc_blk(&mut self) -> Result<u32, SiftError> {
        let mut blk = BlockNo::INVALID.as_u32();
        let mut ok = false;
        unsafe { sift_mf_pg_take_preferred_page_try(self.rel, &mut blk, &mut ok) }?;
        if !ok {
            blk = alloc_meta_page_top_inner(self.rel)?;
        }
        self.pending = blk;
        self.state.created.push(blk);
        self.pending = BlockNo::INVALID.as_u32();
        Ok(blk)
    }
    fn flush_page(&mut self, last: bool) -> Result<(), SiftError> {
        let need_first = self.state.current == BlockNo::INVALID.as_u32();
        let first_blk = if need_first {
            Some(self.alloc_blk()?)
        } else {
            None
        };
        let next = if !last {
            self.alloc_blk()?
        } else {
            BlockNo::INVALID.as_u32()
        };
        let (write_blk, img) = self.state.format_flush_page(first_blk, next)?;
        write_image_inner(self.rel, write_blk, &img)
    }
}
pub unsafe fn sift_rs_mf_batch_new(
    rel: *mut sift_abi::HostRel,
    before: *const SiftPartitionEntry,
    version: u64,
    key_sig: u32,
    new_gen: u64,
    anchor: *const SiftColDeltaAnchor,
) -> *mut c_void {
    unsafe {
        let (Some(b), Some(a)) = (before.as_ref(), anchor.as_ref()) else {
            return ptr::null_mut();
        };
        Box::into_raw(Box::new(ManifestBatchHandle {
            state: ManifestBatchState::begin(*b, version, key_sig, new_gen, *a),
            rel,
            pending: BlockNo::INVALID.as_u32(),
            committed: ptr::null_mut(),
            owned: ptr::null_mut(),
        }))
        .cast()
    }
}
pub unsafe fn sift_rs_mf_batch_set_owner(ptr: *mut ManifestBatchHandle, owned: *mut c_void) {
    if let Some(h) = unsafe { ptr.cast::<ManifestBatchHandle>().as_mut() } {
        h.owned = owned;
    }
}
pub unsafe extern "C" fn sift_rs_mf_batch_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<ManifestBatchHandle>()) };
    }
}
pub unsafe fn sift_rs_mf_batch_put(
    ptr: *mut ManifestBatchHandle,
    part: *const SiftPartDesc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (Some(h), Some(p)) = (ptr.cast::<ManifestBatchHandle>().as_mut(), part.as_ref()) else {
            return Err(SiftError::invalid("sift_rs_mf_batch_put: null pointer"));
        };
        if h.state.page_buf.len() >= sift_f2_manifest::wire::SIFT_PARTLIST_CAP {
            h.flush_page(false)?;
        }
        h.state.push_part(*p)
    }
}
pub unsafe fn sift_rs_mf_batch_flush_final(
    ptr: *mut ManifestBatchHandle,
    committed: *mut bool,
    out_flushed: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (Some(h), Some(fd)) = (
            ptr.cast::<ManifestBatchHandle>().as_mut(),
            out_flushed.as_mut(),
        ) else {
            return Err(SiftError::invalid(
                "sift_rs_mf_batch_flush_final: null pointer",
            ));
        };
        h.committed = committed;
        if !h.state.page_buf.is_empty() {
            h.flush_page(true)?;
            *fd = true;
        } else {
            *fd = false;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_mf_batch_state(
    ptr: *const ManifestBatchHandle,
    out_rel: *mut *mut sift_abi::HostRel,
    out_pending: *mut u32,
    out_committed: *mut *mut bool,
    out_owned: *mut *mut c_void,
    out_created_len: *mut usize,
) -> *const u32 {
    unsafe {
        let Some(h) = ptr.cast::<ManifestBatchHandle>().as_ref() else {
            return ptr::null();
        };
        if let Some(d) = out_rel.as_mut() {
            *d = h.rel;
        }
        if let Some(d) = out_pending.as_mut() {
            *d = h.pending;
        }
        if let Some(d) = out_committed.as_mut() {
            *d = h.committed;
        }
        if let Some(d) = out_owned.as_mut() {
            *d = h.owned;
        }
        if let Some(d) = out_created_len.as_mut() {
            *d = h.state.created.len();
        }
        h.state.created.as_ptr()
    }
}
pub unsafe extern "C" fn sift_manifest_batch_expect(
    batch: *mut SiftManifestBatch,
    input: *const SiftPartDesc,
    dv_len: u32,
) {
    unsafe {
        if let (Some(h), Some(inp)) = (batch.cast::<ManifestBatchHandle>().as_mut(), input.as_ref())
        {
            h.state.expect_input(inp, dv_len);
        }
    }
}
pub(crate) unsafe fn sift_manifest_batch_packed_rewind(batch: *mut ManifestBatchHandle) -> u64 {
    match unsafe { batch.cast::<ManifestBatchHandle>().as_mut() } {
        Some(h) => {
            h.state.packed_pos = 0;
            h.state.packed.len() as u64
        }
        None => 0,
    }
}
pub(crate) unsafe fn sift_manifest_batch_packed_next(
    batch: *mut c_void,
    block: *mut u32,
    slot: *mut u16,
    generation: *mut u64,
) -> bool {
    unsafe {
        let (Some(h), Some(bd), Some(sd), Some(gd)) = (
            batch.cast::<ManifestBatchHandle>().as_mut(),
            block.as_mut(),
            slot.as_mut(),
            generation.as_mut(),
        ) else {
            return false;
        };
        let Some(&(part_gen, blk, sl)) = h.state.packed.get(h.state.packed_pos) else {
            return false;
        };
        h.state.packed_pos += 1;
        *bd = blk;
        *sd = sl;
        *gd = part_gen;
        true
    }
}
pub unsafe extern "C" fn sift_manifest_batch_retire(
    batch: *mut SiftManifestBatch,
    ext: *const CSiftExtent,
    n: i32,
) {
    if n <= 0 {
        return;
    }
    unsafe {
        if let Some(h) = batch.cast::<ManifestBatchHandle>().as_mut() {
            for e in opt_slice(ext, n as usize) {
                h.state.retired.push((e.start, e.nblocks));
            }
        }
    }
}
pub(crate) unsafe fn sift_manifest_batch_rewind(batch: *mut ManifestBatchHandle) -> u64 {
    match unsafe { batch.cast::<ManifestBatchHandle>().as_mut() } {
        Some(h) => {
            h.state.retire_pos = 0;
            h.state.retired.len() as u64
        }
        None => 0,
    }
}
pub(crate) unsafe fn sift_manifest_batch_next(
    batch: *mut c_void,
    out: *mut CSiftExtent,
    capacity: i32,
) -> i32 {
    if capacity <= 0 {
        return 0;
    }
    let (h, dst) = unsafe {
        let Some(h) = batch.cast::<ManifestBatchHandle>().as_mut() else {
            return 0;
        };
        (h, opt_slice_mut(out, capacity as usize))
    };
    let rem = h.state.retired.len().saturating_sub(h.state.retire_pos);
    let take = rem.min(dst.len());
    for (slot, &(start, nblocks)) in dst
        .iter_mut()
        .zip(&h.state.retired[h.state.retire_pos..h.state.retire_pos + take])
    {
        *slot = CSiftExtent { start, nblocks };
    }
    h.state.retire_pos += take;
    take as i32
}
pub(crate) unsafe fn sift_manifest_batch_set_scope_ref(
    batch: *mut ManifestBatchHandle,
    ref_ptr: *const SiftManifestScopeRef,
) {
    unsafe {
        if let (Some(h), Some(r)) = (
            batch.cast::<ManifestBatchHandle>().as_mut(),
            ref_ptr.as_ref(),
        ) {
            h.state.scope_ref = Some(*r);
        }
    }
}
#[derive(Debug)]
pub struct SiftRsMfBatchMetaArgs {
    pub ptr: *const ManifestBatchHandle,
    pub out_before: *mut SiftPartitionEntry,
    pub out_after: *mut SiftPartitionEntry,
    pub out_key_sig: *mut u32,
    pub out_least: *mut u64,
    pub out_oldest: *mut u64,
    pub out_has_scope: *mut bool,
    pub out_scope: *mut SiftManifestScopeRef,
    pub out_nvectors: *mut usize,
}
pub unsafe fn sift_rs_mf_batch_meta(
    SiftRsMfBatchMetaArgs {
        ptr,
        out_before,
        out_after,
        out_key_sig,
        out_least,
        out_oldest,
        out_has_scope,
        out_scope,
        out_nvectors,
    }: SiftRsMfBatchMetaArgs,
) {
    unsafe {
        let Some(h) = ptr.cast::<ManifestBatchHandle>().as_ref() else {
            return;
        };
        let b = &h.state;
        if let Some(d) = out_before.as_mut() {
            *d = b.before;
        }
        if let Some(d) = out_after.as_mut() {
            *d = b.after;
        }
        if let Some(d) = out_key_sig.as_mut() {
            *d = b.key_sig;
        }
        if let Some(d) = out_least.as_mut() {
            *d = b.least;
        }
        if let Some(d) = out_oldest.as_mut() {
            *d = b.oldest;
        }
        if let Some(d) = out_has_scope.as_mut() {
            *d = b.scope_ref.is_some();
        }
        if let (Some(d), Some(sr)) = (out_scope.as_mut(), b.scope_ref) {
            *d = sr;
        }
        if let Some(d) = out_nvectors.as_mut() {
            *d = b.vectors.len();
        }
    }
}
pub unsafe fn sift_rs_mf_batch_entry_current(
    ptr: *const ManifestBatchHandle,
    now: *const SiftPartitionEntry,
    version: u64,
) -> bool {
    match unsafe { (ptr.cast::<ManifestBatchHandle>().as_ref(), now.as_ref()) } {
        (Some(h), Some(n)) => h.state.entry_still_current(n, version),
        _ => false,
    }
}
pub unsafe fn sift_rs_mf_batch_vector_at(
    ptr: *const ManifestBatchHandle,
    idx: usize,
    out_blk: *mut u32,
    out_len: *mut u32,
) -> bool {
    unsafe {
        let (Some(h), Some(bd), Some(ld)) = (
            ptr.cast::<ManifestBatchHandle>().as_ref(),
            out_blk.as_mut(),
            out_len.as_mut(),
        ) else {
            return false;
        };
        let Some(&(blk, len)) = h.state.vectors.get(idx) else {
            return false;
        };
        *bd = blk;
        *ld = len;
        true
    }
}
