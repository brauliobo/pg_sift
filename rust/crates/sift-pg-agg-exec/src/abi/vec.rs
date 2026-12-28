use crate::c::sift_host_alloc;
pub use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64,
    SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
pub use sift_abi::ffi::{CSiftI128, CSiftInterval16};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_agg_group::PACK_MAX_KEYS;
use sift_vec::{SEL_SLACK, STRVIEW_INLINE_MAX, VEC_LEN};
/// C-ABI mirror of `SiftPackSpec` (`src/agg/gen/gen.h`).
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
sift_pg_base::from_zeros!(CSiftStrView);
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
    #[inline]
    pub unsafe fn as_ptr(&self) -> *const u8 {
        if self.len as usize <= STRVIEW_INLINE_MAX {
            ptr::addr_of!(self.prefix).cast()
        } else {
            unsafe { self.u.ptr.cast() }
        }
    }
    #[inline]
    pub unsafe fn as_bytes(&self) -> &[u8] {
        unsafe { crate::guard::opt_slice(self.as_ptr(), self.len as usize) }
    }
}
#[inline]
pub fn make_strview(bytes: &[u8]) -> CSiftStrView {
    let mut sv = CSiftStrView::empty();
    let n = bytes.len();
    sv.len = n as u32;
    if n == 0 {
        return sv;
    }
    let src = bytes.as_ptr();
    unsafe {
        if n > STRVIEW_INLINE_MAX {
            core::ptr::copy_nonoverlapping(src, sv.prefix.as_mut_ptr(), 4);
            sv.u = CSiftStrViewTail { ptr: src.cast() };
            return sv;
        }
        let dst = (&raw mut sv)
            .cast::<u8>()
            .add(core::mem::offset_of!(CSiftStrView, prefix));
        if n >= 8 {
            core::ptr::copy_nonoverlapping(src, dst, 8);
            core::ptr::copy_nonoverlapping(src.add(n - 4), dst.add(n - 4), 4);
        } else if n >= 4 {
            core::ptr::copy_nonoverlapping(src, dst, 4);
            core::ptr::copy_nonoverlapping(src.add(n - 4), dst.add(n - 4), 4);
        } else if n >= 2 {
            core::ptr::copy_nonoverlapping(src, dst, 2);
            *dst.add(n - 1) = *src.add(n - 1);
        } else {
            *dst = *src;
        }
    }
    sv
}
pub use sift_pg_col::host::types::agg::CSiftBatchSel;
#[inline]
pub unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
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
#[cfg(feature = "host-pg")]
use sift_abi::SiftStatus;
pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;
pub const SIFT_HT_GROUP_WIDTH: usize = 16;
pub use crate::consts::SIFT_HT_MIN_SLOTS;
pub const SIFT_HT_MAX_LOAD_NUM: u64 = 7;
pub const SIFT_HT_MAX_LOAD_DEN: u64 = 8;
pub const SIFT_HT_NO_EXT: u32 = u32::MAX;
pub const SIFT_HT_EXT_ALIGN: usize = 64;
pub use crate::consts::{SIFT_TWOLEVEL_BUCKETS, SIFT_TWOLEVEL_THRESHOLD};
/// C-ABI mirror of `SiftGranuleDict` (`src/core/scan_types.h`).
pub use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
/// C-ABI mirror of `SiftBytes` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBytes {
    pub cx: *mut HostMemCtx,
    pub buf: *mut u8,
    pub len: u32,
    pub cap: u32,
}
sift_pg_base::from_zeros!(CSiftBytes);
/// C-ABI mirror of `SiftAggSlot64` (`src/agg/planning.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSlot64 {
    pub hash64: u64,
    pub key: [u64; 2],
    pub flags: u32,
    pub ext_idx: u32,
    pub agg_raw: [u8; 32],
}
/// C-ABI mirror of `SiftSaltedHT` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(CSiftSaltedHT);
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
/// C-ABI mirror of `SiftRadixShape` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
/// C-ABI mirror of `SiftTwoLevelHT` (`src/agg/planning.h`).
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
/// C-ABI mirror of `SiftRecBuf` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecBuf {
    pub p: *mut u8,
    pub cap: u32,
}
/// C-ABI mirror of `SiftRecOrderKey` (`src/agg/planning.h`).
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
/// C-ABI mirror of `SiftRecMerge` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecMerge {
    pub shape: *const CSiftRadixShape,
    pub ht: *mut CSiftSaltedHT,
    pub dist_bytes: u64,
    pub ext_copy: *mut u8,
}
#[cfg(feature = "host-pg")]
pub use crate::abi::handles::sift_host_current_mcxt;
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn sift_host_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    unsafe { crate::abi::handles::sift_host_alloc_huge(cx.cast(), bytes, align, zero, err) }
}
#[cfg(feature = "host-pg")]
pub use crate::abi::handles::sift_host_realloc_huge;
#[cfg(not(feature = "host-pg"))]
pub use sift_pg_base::abi::externs::{sift_host_alloc_huge, sift_host_current_mcxt};
#[cfg(feature = "host-pg")]
pub fn write_err_buf(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) {
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(status, msg, detail.unwrap_or(""), hint.unwrap_or(""));
    }
}
#[inline]
#[cfg(feature = "host-pg")]
pub unsafe fn host_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    unsafe { allocate(cx, bytes, align, zero).map_err(|e| crate::guard::write_error(err, &e)) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn allocate(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, sift_host::SiftError> {
    use crate::abi::pg_leaves::{MemoryContextAllocAligned, c_try, mcxt_alloc_huge, mcxt_cur};
    let target = if cx.is_null() { mcxt_cur() } else { cx };
    if align <= 8 {
        return mcxt_alloc_huge(target, bytes, zero).map(|p| p.cast());
    }
    let flags = 1 | if zero { 4 } else { 0 };
    unsafe { c_try(|| MemoryContextAllocAligned(target, bytes, align, flags)).map(|p| p.cast()) }
}
#[inline]
#[cfg(feature = "host-pg")]
pub unsafe fn host_realloc_huge(
    ptr: *mut u8,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    unsafe { resize(ptr, new_bytes).map_err(|e| crate::guard::write_error(err, &e)) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn resize(
    ptr: *mut u8,
    new_bytes: usize,
) -> Result<*mut u8, sift_host::SiftError> {
    unsafe { crate::abi::pg_leaves::c_try(|| crate::abi::pg_sys::repalloc_huge(ptr, new_bytes)) }
}
#[inline]
#[cfg(feature = "host-pg")]
pub const fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}
const _: () = {
    assert!(core::mem::size_of::<CSiftAggSlot64>() == 64);
    assert!(core::mem::align_of::<CSiftAggSlot64>() == 64);
};
