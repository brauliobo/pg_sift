//! Live C-ABI FFI cutover for Format 2 Preaggregate (`sift-f2-preagg`),
//! Derived Ledger / Lookup / Projection (`sift-f2-derived`), Scope Summary Store
//! (`sift-f2-scope-store`), and LSM Compaction / Vacuum / Drop (`sift-f2-compact`).

pub mod compact;
pub mod compact_epoch;
pub mod derived;
pub mod preagg_rollup;
pub mod preagg_soa;
pub mod preagg_types;
pub mod scope;

use core::ffi::c_void;
use core::ptr;
pub use sift_abi::format::SIFT_BOUND_BYTES;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::SiftErrBuf;

use crate::c_host::{sift_host_alloc, sift_host_free};

pub const SIFT_MANIFEST_TIME_COLS: usize = 2;
/// C-ABI mirror of `SiftSpan` in `src/core/span.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSpan {
    pub ptr: *const u8,
    pub len: usize,
}

/// C-ABI mirror of `SiftPartBuf` in `src/col/f2/part/format.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartBuf {
    pub data: *mut u8,
    pub len: u64,
    pub cap: u64,
}

/// C-ABI mirror of `SiftPartDesc` in `src/core/f2/manifest/manifest.h` (312 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartDesc {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub time_min: [i64; SIFT_MANIFEST_TIME_COLS],
    pub time_max: [i64; SIFT_MANIFEST_TIME_COLS],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub dv_time_min: i64,
    pub dv_time_max: i64,
    pub variant_exact_mask: u64,
    pub member_min: i64,
    pub member_max: i64,
    pub member_bloom: [u64; 4],
}

const _: () = assert!(core::mem::size_of::<SiftPartDesc>() == 312);

/// C-ABI mirror of `SiftPartitionEntry` in `src/core/f2/manifest/manifest.h` (192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartitionEntry {
    pub part_id: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub manifest_blk: u32,
    pub nparts: u32,
    pub manifest_gen: u64,
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
    pub flags: u32,
    pub l1_count_low: u16,
    pub l0_count: u16,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub time_min: [i64; SIFT_MANIFEST_TIME_COLS],
    pub time_max: [i64; SIFT_MANIFEST_TIME_COLS],
}

const _: () = assert!(core::mem::size_of::<SiftPartitionEntry>() == 192);

/// C-ABI mirror of `SiftColDeltaAnchor` in `src/core/f2/col_delta_anchor.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColDeltaAnchor {
    pub magic: u32,
    pub version: u16,
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub pad: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

const _: () = assert!(core::mem::size_of::<SiftColDeltaAnchor>() == 32);

/// Allocates `bytes` in the active host memory context (`CurrentMemoryContext` in PG).
///
/// # Safety
/// Must be called on a host thread with an active memory context.
pub(crate) unsafe fn host_alloc_bytes(bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::zeroed();
    let req = bytes.max(1);
    // SAFETY: `sift_host_alloc` wraps PG allocation in `SIFT_HOST_TRY` and never longjmps.
    unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), req, 0, zero, &mut eb).cast::<u8>() }
}

/// Frees a pointer previously allocated by `host_alloc_bytes` or `palloc`.
///
/// # Safety
/// `ptr` must be null or a valid host allocation.
pub(crate) unsafe fn host_free_ptr(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: caller guarantees `ptr` came from the host allocator.
        unsafe { sift_host_free(ptr) };
    }
}

/// Ensures `buf` has capacity for at least `buf.len + extra` bytes using `sift_host_alloc`.
///
/// # Safety
/// `buf` must point to a valid `SiftPartBuf` whose `data` is null or host-allocated.
pub(crate) unsafe fn part_buf_reserve(buf: &mut SiftPartBuf, extra: u64) -> bool {
    let Some(need) = buf.len.checked_add(extra) else {
        return false;
    };
    if need <= buf.cap {
        return true;
    }
    let grown = if buf.cap <= (1u64 << 20) {
        buf.cap.saturating_mul(2).max(1024)
    } else {
        buf.cap.saturating_add(buf.cap / 2)
    };
    let new_cap = grown.max(need);
    let Ok(new_cap_usize) = usize::try_from(new_cap) else {
        return false;
    };
    // SAFETY: allocates in host memory context; never longjmps.
    let new_data = unsafe { host_alloc_bytes(new_cap_usize, false) };
    if new_data.is_null() {
        return false;
    }
    if !buf.data.is_null() {
        if buf.len > 0 {
            // SAFETY: `buf.data` is valid for `buf.len` readable bytes; `new_data` is distinct.
            unsafe { ptr::copy_nonoverlapping(buf.data, new_data, buf.len as usize) };
        }
        // SAFETY: `buf.data` was allocated by the host allocator.
        unsafe { host_free_ptr(buf.data.cast()) };
    }
    buf.data = new_data;
    buf.cap = new_cap;
    true
}

/// Appends `bytes` to a C `SiftPartBuf`.
///
/// # Safety
/// `buf` must point to a valid `SiftPartBuf`.
pub(crate) unsafe fn part_buf_append(buf: &mut SiftPartBuf, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    // SAFETY: caller guarantees `buf` is valid.
    if !unsafe { part_buf_reserve(buf, bytes.len() as u64) } {
        return false;
    }
    // SAFETY: `part_buf_reserve` ensured `buf.len + bytes.len() <= buf.cap`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf.data.add(buf.len as usize), bytes.len());
    }
    buf.len += bytes.len() as u64;
    true
}

/// Frees and zeroes a C `SiftPartBuf`.
///
/// # Safety
/// `buf` must point to a valid `SiftPartBuf`.
pub(crate) unsafe fn part_buf_free(buf: &mut SiftPartBuf) {
    if !buf.data.is_null() {
        // SAFETY: `buf.data` was allocated by the host allocator.
        unsafe { host_free_ptr(buf.data.cast()) };
    }
    *buf = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
}

#[inline]
pub(crate) fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[off..off + 8]);
    u64::from_le_bytes(b)
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&buf[off..off + 4]);
    u32::from_le_bytes(b)
}

/// Runs `f` with a safe `Span` over `sp`, advancing `sp` on `Some`.
///
/// # Safety
/// `sp` must be null or point to a valid `SiftSpan`.
pub(crate) unsafe fn with_c_span<T>(
    sp: *mut SiftSpan,
    f: impl FnOnce(&mut sift_f2_preagg::wire::Span<'_>) -> Option<T>,
) -> Option<T> {
    if sp.is_null() {
        return None;
    }
    // SAFETY: caller passes a valid `SiftSpan`.
    let sp_ref = unsafe { &mut *sp };
    let src = if sp_ref.len == 0 {
        &[][..]
    } else if sp_ref.ptr.is_null() {
        return None;
    } else {
        // SAFETY: `sp_ref.ptr` holds `sp_ref.len` readable bytes.
        unsafe { core::slice::from_raw_parts(sp_ref.ptr, sp_ref.len) }
    };
    let mut r_sp = sift_f2_preagg::wire::Span::new(src);
    let out = f(&mut r_sp)?;
    let consumed = r_sp.pos();
    // SAFETY: `consumed <= sp_ref.len`.
    sp_ref.ptr = unsafe { sp_ref.ptr.add(consumed) };
    sp_ref.len -= consumed;
    Some(out)
}
