//! Direct C-ABI FFI bridge for `SiftManifestBatch` (`core/f2/manifest/batch.h`),
//! consolidating batch page buffering, flushing, and packed/retired streams in Rust.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::batch_ops::ManifestBatchState;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry,
};
use sift_host::{BlockNo, SiftError};

use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};

use super::CSiftExtent;
use super::fsm_rt_release::alloc_meta_page_top_inner;
use super::mf_io::{sift_mf_pg_take_preferred_page_try, write_image_inner};

struct ManifestBatchHandle {
    state: ManifestBatchState,
    rel: *mut c_void,
    pending: u32,
    committed: *mut bool,
    owned: *mut c_void,
}

impl ManifestBatchHandle {
    fn alloc_blk(&mut self) -> Result<u32, SiftError> {
        let mut blk = BlockNo::INVALID.as_u32();
        let mut ok = false;
        host_try(|eb| unsafe {
            sift_mf_pg_take_preferred_page_try(self.rel, &mut blk, &mut ok, eb)
        })?;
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

/// Creates a `ManifestBatchHandle` (`sift_manifest_batch_begin`).
///
/// # Safety
/// `rel`, `before`, and `anchor` must be valid pointers.
pub unsafe extern "C" fn sift_rs_mf_batch_new(
    rel: *mut c_void,
    before: *const SiftPartitionEntry,
    version: u64,
    key_sig: u32,
    new_gen: u64,
    anchor: *const SiftColDeltaAnchor,
) -> *mut c_void {
    // SAFETY: caller passes valid `before` and `anchor`.
    let (Some(b), Some(a)) = (unsafe { before.as_ref() }, unsafe { anchor.as_ref() }) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(ManifestBatchHandle {
        state: ManifestBatchState::begin(*b, version, key_sig, new_gen, *a),
        rel,
        pending: BlockNo::INVALID.as_u32(),
        committed: ptr::null_mut(),
        owned: ptr::null_mut(),
    }))
    .cast::<c_void>()
}

/// Attaches the PG `SiftRsOwned` slot to a `ManifestBatchHandle`.
///
/// # Safety
/// `ptr` is a live `ManifestBatchHandle`.
pub unsafe extern "C" fn sift_rs_mf_batch_set_owner(ptr: *mut c_void, owned: *mut c_void) {
    // SAFETY: `ptr` is a live `ManifestBatchHandle`.
    if let Some(h) = unsafe { ptr.cast::<ManifestBatchHandle>().as_mut() } {
        h.owned = owned;
    }
}

/// Frees a `ManifestBatchHandle` (safe on null; registered as `sift_rs_own` drop_fn).
///
/// # Safety
/// `ptr` must be null or created by `sift_rs_mf_batch_new`.
pub unsafe extern "C" fn sift_rs_mf_batch_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated with `Box::into_raw` in `sift_rs_mf_batch_new`.
        let _ = unsafe { Box::from_raw(ptr.cast::<ManifestBatchHandle>()) };
    }
}

/// Appends one replacement `SiftPartDesc` to the batch, flushing full pages inside Rust.
///
/// # Safety
/// `ptr`, `part`, `err` valid.
pub unsafe extern "C" fn sift_rs_mf_batch_put(
    ptr: *mut c_void,
    part: *const SiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let (Some(h), Some(p)) = (
            unsafe { ptr.cast::<ManifestBatchHandle>().as_mut() },
            unsafe { part.as_ref() },
        ) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_batch_put: null pointer".to_owned(),
            });
        };
        if h.state.page_buf.len() >= sift_f2_manifest::wire::SIFT_PARTLIST_CAP {
            h.flush_page(false)?;
        }
        h.state.push_part(*p)
    })
}

/// Flushes any buffered final page for `sift_manifest_batch_publish`, returning whether a flush occurred.
///
/// # Safety
/// `ptr`, `committed`, `out_flushed`, `err` valid.
pub unsafe extern "C" fn sift_rs_mf_batch_flush_final(
    ptr: *mut c_void,
    committed: *mut bool,
    out_flushed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `ptr` and `out_flushed`.
        let (Some(h), Some(fd)) = (
            unsafe { ptr.cast::<ManifestBatchHandle>().as_mut() },
            unsafe { out_flushed.as_mut() },
        ) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_batch_flush_final: null pointer".to_owned(),
            });
        };
        h.committed = committed;
        if !h.state.page_buf.is_empty() {
            h.flush_page(true)?;
            *fd = true;
        } else {
            *fd = false;
        }
        Ok(())
    })
}

/// Returns `(data_ptr, len)` of `batch.created` blocks plus handle metadata for `publish`/`end`.
///
/// # Safety
/// `ptr` is a live `ManifestBatchHandle`; non-null output pointers are writable.
pub unsafe extern "C" fn sift_rs_mf_batch_state(
    ptr: *const c_void,
    out_rel: *mut *mut c_void,
    out_pending: *mut u32,
    out_committed: *mut *mut bool,
    out_owned: *mut *mut c_void,
    out_created_len: *mut usize,
) -> *const u32 {
    // SAFETY: caller passes valid `ptr` and optional writable output pointers.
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

/// Direct C-ABI export replacing `sift_manifest_batch_expect` (`core/f2/manifest/batch.h`).
///
/// # Safety
/// `batch` and `input` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_expect(
    batch: *mut c_void,
    input: *const SiftPartDesc,
    dv_len: u32,
) {
    // SAFETY: caller passes valid `batch` and `input`.
    unsafe {
        if let (Some(h), Some(inp)) = (batch.cast::<ManifestBatchHandle>().as_mut(), input.as_ref())
        {
            h.state.expect_input(inp, dv_len);
        }
    }
}

/// Direct C-ABI export replacing `sift_manifest_batch_packed_rewind` (`core/f2/manifest/batch.h`).
///
/// # Safety
/// `batch` is a live `ManifestBatchHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_packed_rewind(batch: *mut c_void) -> u64 {
    // SAFETY: `batch` is a live `ManifestBatchHandle`.
    match unsafe { batch.cast::<ManifestBatchHandle>().as_mut() } {
        Some(h) => {
            h.state.packed_pos = 0;
            h.state.packed.len() as u64
        }
        None => 0,
    }
}

/// Direct C-ABI export replacing `sift_manifest_batch_packed_next` (`core/f2/manifest/batch.h`).
///
/// # Safety
/// `batch`, `block`, `slot`, `generation` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_packed_next(
    batch: *mut c_void,
    block: *mut u32,
    slot: *mut u16,
    generation: *mut u64,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(h), Some(bd), Some(sd), Some(gd)) = (
        unsafe { batch.cast::<ManifestBatchHandle>().as_mut() },
        unsafe { block.as_mut() },
        unsafe { slot.as_mut() },
        unsafe { generation.as_mut() },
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

/// Direct C-ABI export replacing `sift_manifest_batch_retire` (`core/f2/manifest/batch.h`).
///
/// # Safety
/// `batch` is valid; `ext` holds `n` readable `CSiftExtent`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_retire(
    batch: *mut c_void,
    ext: *const CSiftExtent,
    n: i32,
) {
    if n <= 0 {
        return;
    }
    // SAFETY: caller passes valid `batch` and `ext[0..n]`.
    unsafe {
        if let Some(h) = batch.cast::<ManifestBatchHandle>().as_mut() {
            for e in opt_slice(ext, n as usize) {
                h.state.retired.push((e.start, e.nblocks));
            }
        }
    }
}

/// Direct C-ABI export replacing `sift_manifest_batch_rewind` (`core/f2/manifest/batch.h`).
///
/// # Safety
/// `batch` is a live `ManifestBatchHandle`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_rewind(batch: *mut c_void) -> u64 {
    // SAFETY: `batch` is a live `ManifestBatchHandle`.
    match unsafe { batch.cast::<ManifestBatchHandle>().as_mut() } {
        Some(h) => {
            h.state.retire_pos = 0;
            h.state.retired.len() as u64
        }
        None => 0,
    }
}

/// Direct C-ABI export replacing `sift_manifest_batch_next` (`core/f2/manifest/batch.h`).
///
/// # Safety
/// `batch` is valid; `out` holds `capacity` writable `CSiftExtent`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_next(
    batch: *mut c_void,
    out: *mut CSiftExtent,
    capacity: i32,
) -> i32 {
    if capacity <= 0 {
        return 0;
    }
    // SAFETY: caller passes valid `batch` and `out[0..capacity]`.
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

/// Direct C-ABI export replacing `sift_manifest_batch_set_scope_ref` (`core/f2/manifest/batch.h`).
///
/// # Safety
/// `batch` is valid; `ref_ptr` is null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_batch_set_scope_ref(
    batch: *mut c_void,
    ref_ptr: *const SiftManifestScopeRef,
) {
    // SAFETY: caller passes valid `batch` and optional `ref_ptr`.
    unsafe {
        if let (Some(h), Some(r)) = (
            batch.cast::<ManifestBatchHandle>().as_mut(),
            ref_ptr.as_ref(),
        ) {
            h.state.scope_ref = Some(*r);
        }
    }
}

/// Returns read-only view of batch summary fields needed for `build_batch` / `publish`.
///
/// # Safety
/// All non-null output pointers must be writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_mf_batch_meta(
    ptr: *const c_void,
    out_before: *mut SiftPartitionEntry,
    out_after: *mut SiftPartitionEntry,
    out_key_sig: *mut u32,
    out_least: *mut u64,
    out_oldest: *mut u64,
    out_has_scope: *mut bool,
    out_scope: *mut SiftManifestScopeRef,
    out_nvectors: *mut usize,
) {
    // SAFETY: caller passes valid `ptr` and optional writable output pointers.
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

/// Checks whether the current partition entry still matches `batch.before`.
///
/// # Safety
/// `ptr` and `now` must be valid.
pub unsafe extern "C" fn sift_rs_mf_batch_entry_current(
    ptr: *const c_void,
    now: *const SiftPartitionEntry,
    version: u64,
) -> bool {
    // SAFETY: caller passes valid pointers.
    match unsafe { (ptr.cast::<ManifestBatchHandle>().as_ref(), now.as_ref()) } {
        (Some(h), Some(n)) => h.state.entry_still_current(n, version),
        _ => false,
    }
}

/// Gets the `idx`-th expected `(dv_blk, dv_len)` vector from `ManifestBatchHandle`.
///
/// # Safety
/// `ptr`, `out_blk`, `out_len` must be valid.
pub unsafe extern "C" fn sift_rs_mf_batch_vector_at(
    ptr: *const c_void,
    idx: usize,
    out_blk: *mut u32,
    out_len: *mut u32,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(h), Some(bd), Some(ld)) = (
        unsafe { ptr.cast::<ManifestBatchHandle>().as_ref() },
        unsafe { out_blk.as_mut() },
        unsafe { out_len.as_mut() },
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
