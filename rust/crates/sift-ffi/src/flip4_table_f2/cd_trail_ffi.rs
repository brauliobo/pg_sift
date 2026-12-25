//! Thin C-ABI FFI shim driving `#![forbid(unsafe_code)]`
//! `sift_table_f2::col_delta::trail::TrailState` from `src/table/f2/col_delta/maint_pg.c`
//! and `gc.h`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_f2::col_delta::trail::{TrailHost, TrailState};
use sift_table_f2::col_delta::watch_exec::WalkAnchor;

use crate::am_table_ffi::host_helpers::host_alloc;
use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaDirEntry as R3DirEntry;

use super::cd_bridge::CSiftColDeltaAnchor;
use super::sift_col_delta_check_link;
use crate::flip4_table_f2::host_call;
use crate::guard::opt_slice;
pub use crate::r3_tbl2_ffi::cd_dir_cov::CSiftExtent;

/// Callback reading one column-delta block via `SiftColDeltaPageReader` under `SIFT_HOST_TRY`.
pub type TrailReadBlkTryFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;

struct PgTrailHost {
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
}

impl TrailHost for PgTrailHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        // SAFETY: `sift_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS`.
        host_call(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        Ok(())
    }

    fn read_and_check_page(
        &mut self,
        blk: u32,
        dst: &mut [u8],
    ) -> Result<Option<&'static CStr>, SiftError> {
        let mut why: *const c_char = ptr::null();
        // SAFETY: `read_fn` wraps `reader.read` in `SIFT_HOST_TRY`; `dst` is 8192 bytes.
        host_call(|eb| unsafe {
            (self.read_fn)(
                self.read_ctx,
                blk,
                dst.as_mut_ptr().cast::<c_char>(),
                &mut why,
                eb,
            )
        })?;
        // SAFETY: `dst` is an 8192-byte page and `why` is null or a static C string.
        Ok(unsafe { super::finish_page_check(dst, why) })
    }

    fn check_link(&self, page: &[u8], depth: i32, prev_blk: u32) -> Option<&'static CStr> {
        // SAFETY: `page` is an 8192-byte column-delta page; returned `why` is null or static C string.
        unsafe {
            let why = sift_col_delta_check_link(page.as_ptr(), depth, prev_blk);
            if why.is_null() {
                None
            } else {
                Some(CStr::from_ptr(why))
            }
        }
    }
}

/// Allocates and finishes opening a `TrailState` handle (`trail_finish` in `maint_pg.c`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_open(
    part_id: u64,
    anchor: *const CSiftColDeltaAnchor,
    entries: *const R3DirEntry,
    dir_blks: *const u32,
    ndir: c_int,
    pre: *const c_void,
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
    out_handle: *mut *mut c_void,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `anchor`, `out_handle`, and `why_out` are valid.
        let (anc, ent_blks_opt, d_blks, pre_ref) = unsafe {
            *out_handle = ptr::null_mut();
            *why_out = ptr::null();
            let a = *anchor;
            let walk_a = WalkAnchor {
                magic: a.magic,
                version: a.version,
                npages: a.npages,
                delta_head_blkno: a.delta_head_blkno,
                flags: a.flags,
                pad: a.pad,
            };
            let eb_opt = if !entries.is_null() {
                Some(
                    opt_slice(entries, usize::from(a.npages))
                        .iter()
                        .map(|e| e.blkno)
                        .collect::<Vec<u32>>(),
                )
            } else {
                None
            };
            let db = opt_slice(dir_blks, ndir.max(0) as usize).to_vec();
            let pr = pre.cast::<TrailState>().as_ref();
            (walk_a, eb_opt, db, pr)
        };
        let mut trail = Box::new(TrailState::new(part_id));
        let mut host = PgTrailHost { read_fn, read_ctx };
        if let Some(why) =
            trail.finish_open(&mut host, anc, ent_blks_opt.as_deref(), d_blks, pre_ref)?
        {
            // SAFETY: `why_out` is writable and `why` is a static C string.
            unsafe { *why_out = why.as_ptr() };
            return Ok(());
        }
        // SAFETY: `out_handle` is writable.
        unsafe { *out_handle = Box::into_raw(trail).cast::<c_void>() };
        Ok(())
    })
}

/// Drops a `TrailState` handle.
///
/// # Safety
/// `ptr` must be null or returned by `sift_rs_trail_open` and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated by `Box::into_raw` in `sift_rs_trail_open`.
        let _ = unsafe { Box::from_raw(ptr.cast::<TrailState>()) };
    }
}

/// Reads page `from + idx` of `trail` into its internal buffer and returns a pointer + record count.
///
/// # Safety
/// `ptr` and non-null output pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_read_page(
    ptr: *mut c_void,
    idx: c_int,
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
    page_out: *mut *const c_char,
    nrec_out: *mut u32,
    first_seq_out: *mut u32,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ptr` is valid; output pointers writable when non-null.
        let Some(trail) = (unsafe { ptr.cast::<TrailState>().as_mut() }) else {
            return Ok(());
        };
        let mut host = PgTrailHost { read_fn, read_ctx };
        let i = idx.max(0) as usize;
        match trail.read_page_at(&mut host, i)? {
            Ok(nrec) => {
                let meta = trail.meta_at(i);
                // SAFETY: output pointers are writable when non-null.
                unsafe {
                    *why_out = ptr::null();
                    *page_out = trail.page_buf.as_ptr().cast::<c_char>();
                    if !nrec_out.is_null() {
                        *nrec_out = nrec;
                    }
                    if !first_seq_out.is_null() {
                        *first_seq_out = meta.first_seq;
                    }
                }
            }
            Err(why) => {
                // SAFETY: `why_out` is writable and `why` is a static C string.
                unsafe { *why_out = why.as_ptr() };
            }
        }
        Ok(())
    })
}

/// Returns summary metadata of `trail` (`npages`, `ndir`, `from`, `nrecords`, `head_gen`, `min_xid`, `prefix_held`).
///
/// # Safety
/// `ptr` may be null; non-null output pointers must be writable.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_info(
    ptr: *const c_void,
    npages_out: *mut c_int,
    ndir_out: *mut c_int,
    from_out: *mut c_int,
    nrecords_out: *mut u32,
    head_gen_out: *mut u64,
    min_xid_out: *mut u64,
    prefix_held_out: *mut bool,
) {
    // SAFETY: caller guarantees `ptr` is null or valid and non-null outputs are writable.
    unsafe {
        let Some(t) = ptr.cast::<TrailState>().as_ref() else {
            if !npages_out.is_null() {
                *npages_out = 0;
            }
            return;
        };
        if !npages_out.is_null() {
            *npages_out = t.pages.len() as c_int;
        }
        if !ndir_out.is_null() {
            *ndir_out = t.dir_blks.len() as c_int;
        }
        if !from_out.is_null() {
            *from_out = t.from as c_int;
        }
        if !nrecords_out.is_null() {
            *nrecords_out = t.nrecords;
        }
        if !head_gen_out.is_null() {
            *head_gen_out = t.head_gen;
        }
        if !min_xid_out.is_null() {
            *min_xid_out = t.min_xid;
        }
        if !prefix_held_out.is_null() {
            *prefix_held_out = t.prefix_held;
        }
    }
}

/// Sets `trail.from` offset and returns `(blk, nrecords)` of page `idx` if queried.
///
/// # Safety
/// `ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_set_from(ptr: *mut c_void, from: c_int) {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    if let Some(t) = unsafe { ptr.cast::<TrailState>().as_mut() } {
        t.from = from.max(0) as usize;
    }
}

/// Returns `trail.pages[idx].blk` or `InvalidBlockNumber`, and optionally `nrecords`.
///
/// # Safety
/// `ptr` must be valid; `nrec_out` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_page_meta(
    ptr: *const c_void,
    idx: c_int,
    nrec_out: *mut u32,
) -> u32 {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    let Some(t) = (unsafe { ptr.cast::<TrailState>().as_ref() }) else {
        return u32::MAX;
    };
    let Some(m) = t.pages.get(idx.max(0) as usize) else {
        return u32::MAX;
    };
    if !nrec_out.is_null() {
        // SAFETY: `nrec_out` is writable.
        unsafe { *nrec_out = m.nrecords };
    }
    m.blk
}

/// Returns `trail.dir_blks[idx]` or `InvalidBlockNumber`.
///
/// # Safety
/// `ptr` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_dir_blk_at(ptr: *const c_void, idx: c_int) -> u32 {
    // SAFETY: caller guarantees `ptr` is valid when non-null.
    unsafe { ptr.cast::<TrailState>().as_ref() }
        .and_then(|t| t.dir_blks.get(idx.max(0) as usize).copied())
        .unwrap_or(u32::MAX)
}

/// Allocates a `palloc` `SiftExtent[n]` for `trail.pages[from..from+count]` (or all pages if `count <= 0`).
///
/// # Safety
/// `ptr` and `n_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_extents(
    ptr: *const c_void,
    from: c_int,
    count: c_int,
    n_out: *mut c_int,
) -> *mut CSiftExtent {
    // SAFETY: caller guarantees `ptr` is valid and `n_out` is writable.
    unsafe {
        let Some(t) = ptr.cast::<TrailState>().as_ref() else {
            if !n_out.is_null() {
                *n_out = 0;
            }
            return ptr::null_mut();
        };
        let start = from.max(0) as usize;
        let len = if count > 0 {
            (count as usize).min(t.pages.len().saturating_sub(start))
        } else {
            t.pages.len().saturating_sub(start)
        };
        let alloc_n = len.max(1);
        let buf = host_alloc(
            ptr::null_mut(),
            alloc_n * size_of::<CSiftExtent>(),
            4,
            false,
        )
        .cast::<CSiftExtent>();
        if buf.is_null() {
            return ptr::null_mut();
        }
        for i in 0..len {
            *buf.add(i) = CSiftExtent {
                start: t.pages[start + i].blk,
                nblocks: 1,
            };
        }
        if !n_out.is_null() {
            *n_out = len as c_int;
        }
        buf
    }
}

/// Copies `trail.dir_blks` into a `palloc` `BlockNumber[]` (for `edit->struct_release`).
///
/// # Safety
/// `ptr` and `ndir_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_trail_copy_dir_blks(
    ptr: *const c_void,
    ndir_out: *mut c_int,
) -> *mut u32 {
    // SAFETY: caller guarantees `ptr` is valid and `ndir_out` is writable.
    unsafe {
        let Some(t) = ptr.cast::<TrailState>().as_ref() else {
            if !ndir_out.is_null() {
                *ndir_out = 0;
            }
            return ptr::null_mut();
        };
        if !ndir_out.is_null() {
            *ndir_out = t.dir_blks.len() as c_int;
        }
        if t.dir_blks.is_empty() {
            return ptr::null_mut();
        }
        let buf = host_alloc(
            ptr::null_mut(),
            t.dir_blks.len() * size_of::<u32>(),
            4,
            false,
        )
        .cast::<u32>();
        if !buf.is_null() {
            ptr::copy_nonoverlapping(t.dir_blks.as_ptr(), buf, t.dir_blks.len());
        }
        buf
    }
}
