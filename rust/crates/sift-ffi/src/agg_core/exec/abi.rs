//! Shared C-ABI mirrors, constants, and host allocation helpers for `agg_core::exec`.

pub use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64,
    SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_agg_group::PACK_MAX_KEYS;
use sift_vec::{SEL_SLACK, STRVIEW_INLINE_MAX, VEC_LEN, VEC_WORDS};

use crate::c_host::sift_host_alloc;

pub use sift_abi::ffi::{CSiftI128, CSiftInterval16};

/// C-ABI mirror of `SiftPackSpec` (`src/agg/group/fast.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPackSpec {
    pub nk: c_int,
    pub width: [u8; PACK_MAX_KEYS],
    pub sign: [bool; PACK_MAX_KEYS],
    pub shift: [u8; PACK_MAX_KEYS],
}

/// C-ABI mirror of `SiftUuid16` (`src/agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftUuid16 {
    pub hi: u64,
    pub lo: u64,
}

/// Tail union of `SiftStrView` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftStrViewTail {
    pub tail: [u8; 8],
    pub ptr: *const c_char,
    pub offset: u64,
}

impl core::fmt::Debug for CSiftStrViewTail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // SAFETY: reading raw 64-bit representation for debug formatting only.
        let bits = unsafe { self.offset };
        write!(f, "CSiftStrViewTail(0x{bits:016x})")
    }
}

/// C-ABI mirror of `SiftStrView` (`src/agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone)]
pub struct CSiftStrView {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: CSiftStrViewTail,
}

impl core::fmt::Debug for CSiftStrView {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CSiftStrView")
            .field("len", &self.len)
            .field("prefix", &self.prefix)
            .finish()
    }
}

impl CSiftStrView {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            len: 0,
            prefix: [0; 4],
            u: CSiftStrViewTail { offset: 0 },
        }
    }

    /// Returns the bytes referenced by this string view.
    ///
    /// # Safety
    /// When `self.len > 12`, `self.u.ptr` must point to at least `self.len` readable bytes.
    #[inline]
    pub unsafe fn as_bytes(&self) -> &[u8] {
        let len = self.len as usize;
        if len == 0 {
            return &[];
        }
        if len <= STRVIEW_INLINE_MAX {
            // SAFETY: `self` is a `#[repr(C)]` struct whose `prefix` (4 bytes) is immediately
            // followed by `u.tail` (8 bytes); deriving from `self as *const Self` preserves
            // Stacked Borrows provenance across all 12 inline bytes.
            unsafe {
                let base = (self as *const Self)
                    .cast::<u8>()
                    .add(core::mem::offset_of!(Self, prefix));
                slice::from_raw_parts(base, len)
            }
        } else {
            // SAFETY: caller guarantees `u.ptr` is valid for `len` bytes when `len > 12`.
            let p = unsafe { self.u.ptr };
            if p.is_null() {
                return &[];
            }
            // SAFETY: `p` is non-null and valid for `len` readable bytes.
            unsafe { slice::from_raw_parts(p.cast::<u8>(), len) }
        }
    }
}

/// C-ABI mirror of `SiftVec` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVec {
    pub data: *mut c_void,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub r#type: u32,
    pub scale: i16,
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}

impl CSiftVec {
    /// Returns an empty dense `CSiftVec` shell initialized for vector type `ty`.
    #[inline]
    pub const fn empty_typed(ty: u32) -> Self {
        Self {
            r#type: ty,
            dense: true,
            typbyval: true,
            all_valid: false,
            len: 0,
            scale: 0,
            typid: 0,
            typlen: 0,
            data: ptr::null_mut(),
            valid: ptr::null_mut(),
            sel: ptr::null_mut(),
            dict: ptr::null(),
            nan: ptr::null(),
        }
    }

    /// Checks whether row `r` is non-null (`sift_vec_valid_at`).
    ///
    /// # Safety
    /// When `!self.all_valid`, `self.valid` must point to at least `(r / 64) + 1` readable `u64` words.
    #[inline]
    pub unsafe fn valid_at(&self, r: usize) -> bool {
        if self.all_valid || self.valid.is_null() {
            return true;
        }
        // SAFETY: caller guarantees `self.valid` covers word `r >> 6`.
        let word = unsafe { *self.valid.add(r >> 6) };
        ((word >> (r & 63)) & 1) != 0
    }

    /// Reads integer value at row `r` as `i64` (`sift_vec_int`).
    ///
    /// # Safety
    /// `self.data` must point to a valid array of `self.type` with at least `r + 1` elements.
    #[inline]
    pub unsafe fn int_at(&self, r: usize) -> i64 {
        match self.r#type {
            // SAFETY: caller guarantees `self.data` holds `i32` lanes.
            SVEC_I32 => i64::from(unsafe { *self.data.cast::<i32>().add(r) }),
            // SAFETY: caller guarantees `self.data` holds `u8` lanes.
            SVEC_BOOL => i64::from(unsafe { *self.data.cast::<u8>().add(r) }),
            // SAFETY: caller guarantees `self.data` holds `i64` lanes.
            _ => unsafe { *self.data.cast::<i64>().add(r) },
        }
    }
}

/// C-ABI mirror of `SiftBatchSel` (`src/agg/batch.h`, `src/agg/vec.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchSel {
    pub mask: [u64; VEC_WORDS],
    pub sel: [u16; VEC_LEN + SEL_SLACK],
    pub n_raw: u16,
    pub n_active: u16,
    pub all_active: bool,
    pub has_sel: bool,
}

/// Allocates `bytes` (aligned to `align`, optionally zeroed) in host `MemoryContext` without longjmp.
///
/// # Safety
/// `cx` must be null (uses `CurrentMemoryContext`) or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps PG allocations in `SIFT_HOST_TRY`, never longjmping into Rust.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, align, zero, &mut eb) }
}

const _: () = {
    assert!(core::mem::size_of::<CSiftI128>() == 16);
    assert!(core::mem::size_of::<CSiftInterval16>() == 16);
    assert!(core::mem::size_of::<CSiftStrView>() == 16);
    assert!(core::mem::offset_of!(CSiftBatchSel, mask) == 0);
    assert!(core::mem::offset_of!(CSiftBatchSel, sel) == 256);
    assert!(core::mem::offset_of!(CSiftBatchSel, n_raw) == 256 + (VEC_LEN + SEL_SLACK) * 2);
};

pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;

#[cfg(feature = "host-pg")]
use sift_abi::SiftStatus;

pub const SIFT_HT_GROUP_WIDTH: usize = 16;
pub const SIFT_HT_MIN_SLOTS: u32 = 64;
pub const SIFT_HT_MAX_LOAD_NUM: u64 = 7;
pub const SIFT_HT_MAX_LOAD_DEN: u64 = 8;
pub const SIFT_HT_NO_EXT: u32 = u32::MAX;
pub const SIFT_HT_EXT_ALIGN: usize = 64;
pub const SIFT_TWOLEVEL_BUCKETS: usize = 256;
pub const SIFT_TWOLEVEL_THRESHOLD: u32 = 98_304;

/// C-ABI mirror of `SiftGranuleDict` (`src/core/scan_types.h`).
#[allow(unused_imports)]
pub use crate::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

/// C-ABI mirror of `SiftBytes` (`src/agg/bytes.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBytes {
    pub cx: *mut HostMemCtx,
    pub buf: *mut u8,
    pub len: u32,
    pub cap: u32,
}

/// C-ABI mirror of `SiftAggSlot64` (`src/agg/ht/ht.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSlot64 {
    pub hash64: u64,
    pub key: [u64; 2],
    pub flags: u32,
    pub ext_idx: u32,
    pub agg_raw: [u8; 32],
}

/// C-ABI mirror of `SiftSaltedHT` (`src/agg/ht/ht.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSaltedHT {
    pub ctrl: *mut u8,
    pub slots: *mut CSiftAggSlot64,
    pub capacity: u32,
    pub mask: u32,
    pub count: u32,
    pub grow_at: u32,
    pub lock_at: u32,
    pub gen_id: u32,
    pub cxt: *mut HostMemCtx,
    pub key_is_wide: bool,
    pub key_is_text: bool,
    pub ext_stride: u32,
    pub ext_dist_off: u32,
    pub ext_used: u32,
    pub ext_cap: u32,
    pub ext_slab: *mut u8,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub arena: *mut c_void,
    pub inline_ext: bool,
}

/// C-ABI mirror of `SiftDistSet` (`src/agg/ht/dist.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDistSet {
    pub cells: *mut u64,
    pub cap: u32,
    pub used: u32,
    pub has_zero: bool,
    pub wide: bool,
    pub chunk: *mut *mut u8,
    pub nchunk: u32,
    pub chunk_cap: u32,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub final_count: u64,
    pub arena_bytes: u64,
    pub cxt: *mut HostMemCtx,
}

/// C-ABI mirror of `SiftRadixShape` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRadixShape {
    pub wide_key: bool,
    pub inline_ext: bool,
    pub ext_stride: u32,
    pub ext_dist_off: u32,
    pub ctx: *const c_void,
    pub init: *const c_void,
    pub merge: *const c_void,
    pub flush: *const c_void,
    pub merge_rec: *const c_void,
    pub part_begin: *const c_void,
    pub held: *const c_void,
}

/// C-ABI mirror of `SiftTwoLevelHT` (`src/agg/ht/twolevel.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoLevelHT {
    pub shape: CSiftRadixShape,
    pub cxt: *mut HostMemCtx,
    pub two_level: bool,
    pub single: CSiftSaltedHT,
    pub buckets: [CSiftSaltedHT; SIFT_TWOLEVEL_BUCKETS],
    pub bucket_init: [bool; SIFT_TWOLEVEL_BUCKETS],
    pub bucket_epoch: [u64; SIFT_TWOLEVEL_BUCKETS],
    pub spilled_mask: [u64; SIFT_TWOLEVEL_BUCKETS / 64],
    pub epoch: u64,
    pub count: u64,
    pub evictions: u32,
}

/// C-ABI mirror of `SiftRecBuf` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecBuf {
    pub p: *mut u8,
    pub cap: u32,
}

/// C-ABI mirror of `SiftRecOrderKey` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecOrderKey {
    pub kind: u32,
    pub nulls: u64,
    pub key: *const u8,
    pub klen: u32,
    pub value: *const u8,
    pub vlen: u32,
}

/// C-ABI mirror of `SiftRecMerge` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecMerge {
    pub shape: *const CSiftRadixShape,
    pub ht: *mut CSiftSaltedHT,
    pub dist_bytes: u64,
    pub ext_copy: *mut u8,
}

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn sift_host_current_mcxt() -> *mut HostMemCtx {
    crate::r3_aex_ffi::handles::sift_host_current_mcxt().cast()
}

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn sift_host_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { crate::r3_aex_ffi::handles::sift_host_alloc_huge(cx.cast(), bytes, align, zero, err) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn sift_host_realloc_huge(
    ptr: *mut c_void,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { crate::r3_aex_ffi::handles::sift_host_realloc_huge(ptr, new_bytes, err) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn sift_host_mem_release_os(bytes: u64) {
    crate::r3_aex_ffi::handles::sift_host_mem_release_os(bytes);
}

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    pub fn sift_host_realloc_huge(
        ptr: *mut c_void,
        new_bytes: usize,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    pub fn sift_host_mem_release_os(bytes: u64);
}
#[cfg(not(feature = "host-pg"))]
#[allow(unused_imports)]
pub use crate::abi::externs::{sift_host_alloc_huge, sift_host_current_mcxt};

/// Writes a status + message + optional detail/hint into `err` when non-null.
#[cfg(feature = "host-pg")]
pub(crate) fn write_err_buf(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) {
    // SAFETY: `err` is null or a valid writable `SiftErrBuf`.
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(status, msg, detail.unwrap_or(""), hint.unwrap_or(""));
    }
}

/// Allocates `bytes` (aligned to `align`, optionally zeroed, `MCXT_ALLOC_HUGE`) in `cx`.
///
/// # Safety
/// `cx` must be null (uses `CurrentMemoryContext`) or a valid host `MemoryContext`.
#[inline]
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn host_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut local_eb = SiftErrBuf::zeroed();
    let eb_ptr = if err.is_null() { &mut local_eb } else { err };
    // SAFETY: `sift_host_alloc_huge` wraps PG allocation in `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_alloc_huge(cx, bytes, align, zero, eb_ptr) };
    if p.is_null() {
        // SAFETY: `eb_ptr` is valid and written by `sift_host_alloc_huge` on failure.
        let raw = unsafe { (*eb_ptr).status };
        let st = SiftStatus::from_u32(raw);
        Err(if st.is_ok() { SiftStatus::ErrOom } else { st })
    } else {
        Ok(p)
    }
}

/// Reallocates `ptr` to `new_bytes` with `MCXT_ALLOC_HUGE`.
///
/// # Safety
/// `ptr` must be a valid pointer previously allocated in PG `MemoryContext`.
#[inline]
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn host_realloc_huge(
    ptr: *mut c_void,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut local_eb = SiftErrBuf::zeroed();
    let eb_ptr = if err.is_null() { &mut local_eb } else { err };
    // SAFETY: `sift_host_realloc_huge` wraps PG `repalloc_huge` in `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_realloc_huge(ptr, new_bytes, eb_ptr) };
    if p.is_null() {
        // SAFETY: `eb_ptr` is valid and written on failure.
        let raw = unsafe { (*eb_ptr).status };
        let st = SiftStatus::from_u32(raw);
        Err(if st.is_ok() { SiftStatus::ErrOom } else { st })
    } else {
        Ok(p)
    }
}

#[inline]
#[cfg(feature = "host-pg")]
pub(crate) const fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}

const _: () = {
    assert!(core::mem::size_of::<CSiftAggSlot64>() == 64);
    assert!(core::mem::align_of::<CSiftAggSlot64>() == 64);
};
